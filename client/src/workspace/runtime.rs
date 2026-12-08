use super::{Event, Update};
use crate::i18n::{is_zh, tr};
use crate::registry::Registry;
use async_channel::{Receiver, Sender, unbounded};
use std::{fs, path::PathBuf, thread};

type Job = Box<dyn FnOnce() + Send>;
type StoreJob = Box<dyn FnOnce(&mut Registry) -> Result<Event, String> + Send>;

#[derive(Clone)]
pub(super) struct Pool {
    jobs: Sender<Job>,
    events: Sender<Update>,
}

impl Pool {
    fn new(name: &str, threads: usize, events: Sender<Update>) -> Self {
        let (jobs, queue) = unbounded::<Job>();
        for i in 0..threads {
            let queue = queue.clone();
            thread::Builder::new()
                .name(format!("githalo-{name}-{i}"))
                .spawn(move || {
                    while let Ok(job) = queue.recv_blocking() {
                        job();
                    }
                })
                .expect("start application worker");
        }
        Self { jobs, events }
    }
    pub(super) fn run(&self, f: impl FnOnce() -> Event + Send + 'static) {
        let events = self.events.clone();
        self.execute(move || {
            let _ = events.send_blocking(Update(f()));
        });
    }
    pub(super) fn execute(&self, job: impl FnOnce() + Send + 'static) {
        let events = self.events.clone();
        let _ = self.jobs.try_send(Box::new(move || {
            if !events.is_closed() {
                job();
            }
        }));
    }
}

pub(super) struct Runtime {
    pub(super) status: Pool,
    /// 低并发独立线程池：专用于后台轻量统计各仓库本地改动数，绝不阻塞主线程或核心状态/详情池。
    pub(super) dirty: Pool,
    /// 高优先级可视详情线程池（提交图、变更文件、Diff、项目文件读取、弹窗按需加载）。
    pub(super) detail: Pool,
    /// 低优先级后台预取线程池（分支树、Stash/Shelf 徽章、操作状态、所属分支等），
    /// 彻底避免预取队列对切仓首屏 History/Changes/Diff 产生队头阻塞。
    pub(super) prefetch: Pool,
    pub(super) fetch: Pool,
    /// 低并发独立线程池：专用于后台静默自动 Fetch，避免队头阻塞手动 Fetch / 本地状态池，
    /// 并确保 write -> auto_fetch 与 fetch -> auto_fetch 单向等待无环永不死锁。
    pub(super) auto_fetch: Pool,
    pub(super) write: Pool,
    /// 单线程本地文件 I/O 池：保证同一文件连续保存/重命名/删除严格 FIFO 保序，
    /// 且不被网络 Pull/Push 写池阻塞。
    pub(super) file_io: Pool,
    pub(super) scan: Pool,
    store_queue: Sender<StoreJob>,
    events: Sender<Update>,
}

#[derive(Clone)]
pub(super) struct StoreHandle {
    store_queue: Sender<StoreJob>,
    events: Sender<Update>,
}

impl StoreHandle {
    pub(super) fn run(
        &self,
        op: impl FnOnce(&mut Registry) -> Result<Event, String> + Send + 'static,
    ) {
        if self.store_queue.try_send(Box::new(op)).is_err() {
            let _ = self.events.try_send(Update(Event::Error(
                tr("仓库登记不可用", "The repository registry is unavailable").into(),
            )));
        }
    }

    /// Runs a fast read-only query on the single dedicated SQLite worker thread so worker pools
    /// never open competing SQLite connections or contend on WAL locks.
    pub(super) fn query<T: Send + 'static>(
        &self,
        op: impl FnOnce(&mut Registry) -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        self.store_queue
            .try_send(Box::new(move |db| {
                let _ = tx.send(op(db));
                Ok(Event::Noop)
            }))
            .map_err(|_| {
                tr("仓库登记不可用", "The repository registry is unavailable").to_owned()
            })?;
        rx.recv().map_err(|_| {
            tr("仓库登记不可用", "The repository registry is unavailable").to_owned()
        })?
    }
}

impl Runtime {
    pub(super) fn new(path: PathBuf) -> (Self, Receiver<Update>) {
        let (events, receiver) = unbounded();
        let (store_queue, queue) = unbounded::<StoreJob>();
        let results = events.clone();
        thread::Builder::new()
            .name("githalo-registry".into())
            .spawn(move || {
                let open = || -> Result<Registry, String> {
                    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                    }
                    Registry::open(&path).map_err(|e| e.to_string())
                };
                let mut db = match open() {
                    Ok(db) => db,
                    Err(e) => {
                        let _ = results.send_blocking(Update(Event::Error(if is_zh() {
                            format!("无法打开仓库登记（{e}）")
                        } else {
                            format!("Could not open the repository registry ({e})")
                        })));
                        return;
                    }
                };
                let mut send = |op: StoreJob| {
                    let event = op(&mut db).unwrap_or_else(Event::Error);
                    if matches!(event, Event::Noop) {
                        return !results.is_closed();
                    }
                    results.send_blocking(Update(event)).is_ok()
                };
                if !send(Box::new(|db| {
                    Ok(Event::Board {
                        board: db.board().map_err(|e| e.to_string())?,
                        reload: false,
                        notice: None,
                    })
                })) {
                    return;
                }
                while let Ok(op) = queue.recv_blocking() {
                    if !send(op) {
                        break;
                    }
                }
            })
            .expect("start registry worker");
        let cpus = thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(4);
        let status_threads = cpus.clamp(4, 8);
        let dirty_threads = (cpus / 3).clamp(2, 3);
        let detail_threads = (cpus / 2).clamp(3, 4);
        let fetch_threads = (cpus / 2).clamp(4, 6);
        (
            Self {
                status: Pool::new("status", status_threads, events.clone()),
                dirty: Pool::new("dirty", dirty_threads, events.clone()),
                detail: Pool::new("details", detail_threads, events.clone()),
                prefetch: Pool::new("prefetch", 2, events.clone()),
                fetch: Pool::new("fetch", fetch_threads, events.clone()),
                auto_fetch: Pool::new("auto-fetch", 2, events.clone()),
                // Allow concurrent writes across distinct repositories (e.g. pulling one sub-repo
                // while committing or pushing another); same-worktree & shared-common-dir
                // serialization is enforced in `Workspace::write_with_progress`.
                write: Pool::new("write", 3, events.clone()),
                file_io: Pool::new("file-io", 1, events.clone()),
                scan: Pool::new("scan", 2, events.clone()),
                store_queue,
                events,
            },
            receiver,
        )
    }
    pub(super) fn events_sender(&self) -> Sender<Update> {
        self.events.clone()
    }

    pub(super) fn store_handle(&self) -> StoreHandle {
        StoreHandle {
            store_queue: self.store_queue.clone(),
            events: self.events.clone(),
        }
    }

    pub(super) fn store(
        &self,
        op: impl FnOnce(&mut Registry) -> Result<Event, String> + Send + 'static,
    ) {
        self.store_handle().run(op);
    }
}
