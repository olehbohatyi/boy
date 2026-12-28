//! Several programs at once. The network is slow and does not mind company: releases are
//! looked for and files come down in threads. All else, such as a question, unpacking and
//! the lock, is done by the main thread, one program at a time, with the news it gets from
//! `Crew::next`.

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::cmds::insert;
use crate::defs::Def;
use crate::from;
use crate::home::{Home, Part};
#[cfg(test)]
use crate::http::fake;
use crate::line;
use crate::rels::Release;
use crate::stop;

/// How many releases are looked for at once: small pages, mostly of one host.
pub const FINDS: usize = 8;

/// How many files come down at once, and so how many bars there are at most.
const LOADS: usize = 4;

/// How long the threads have to end after Ctrl+C. One that hears nothing from its server
/// is not waited for.
const GRACE: Duration = Duration::from_secs(1);

/// What a thread did for a program.
pub enum News {
    Found(Result<Release>),
    /// The release with its file, which is checked.
    Loaded(Release, Result<Part>),
}

pub struct Crew {
    home: Home,
    finds: Gang,
    loads: Gang,
    sender: Sender<(usize, std::thread::Result<News>)>,
    news: Receiver<(usize, std::thread::Result<News>)>,
    /// How many tasks have not brought their news yet.
    open: usize,
}

impl Crew {
    pub fn new(home: &Home) -> Self {
        let (sender, news) = channel();
        Self {
            home: home.clone(),
            finds: Gang::new(FINDS),
            loads: Gang::new(LOADS),
            sender,
            news,
            open: 0,
        }
    }

    /// Look for the release of the program `id`: the latest one, or the version `pin`.
    pub fn find(&mut self, id: usize, def: Arc<Def>, pin: Option<String>) {
        let task = self.task(id, move || News::Found(from::release(&def, pin.as_deref())));
        self.finds.add(task);
    }

    /// Download the file of `release` for the program `id` and check it.
    pub fn load(&mut self, id: usize, release: Release) {
        let home = self.home.clone();
        let task = self.task(id, move || {
            let part = insert::fetch(&home, &release);
            News::Loaded(release, part)
        });
        self.loads.add(task);
    }

    fn task(&mut self, id: usize, work: impl FnOnce() -> News + Send + 'static) -> Task {
        self.open += 1;
        let sender = self.sender.clone();
        #[cfg(test)]
        let web = fake::share();
        Box::new(move || {
            #[cfg(test)]
            fake::join(web);
            // A panic goes on in the main thread, which would wait for this news forever.
            let news = catch_unwind(AssertUnwindSafe(work));
            // Nobody listens after Ctrl+C: a file that came goes with its `Part`.
            let _ = sender.send((id, news));
        })
    }

    /// Wait for the next news: which program and what. `None` when there is nothing more
    /// to wait for; an error after Ctrl+C.
    pub fn next(&mut self) -> Result<Option<(usize, News)>> {
        while self.open > 0 {
            stop::check()?;
            // In small pieces, so that Ctrl+C is seen.
            match self.news.recv_timeout(Duration::from_millis(50)) {
                Ok((id, news)) => {
                    self.open -= 1;
                    let news = news.unwrap_or_else(|panic| resume_unwind(panic));
                    return Ok(Some((id, news)));
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => unreachable!("`sender` is here"),
            }
        }
        Ok(None)
    }
}

/// Left with open tasks, such as after Ctrl+C: the threads see it too and end, and what
/// they have in `temp/` goes.
impl Drop for Crew {
    fn drop(&mut self) {
        if self.open == 0 || std::thread::panicking() {
            return;
        }
        let until = Instant::now() + GRACE;
        while self.open > 0
            && let Some(left) = until.checked_duration_since(Instant::now())
            && self.news.recv_timeout(left).is_ok()
        {
            self.open -= 1;
        }
        if self.open > 0 {
            line::close();
            self.home.sweep();
        }
    }
}

type Task = Box<dyn FnOnce() + Send>;

/// Threads that do tasks in the order they came, at most `most` at once.
struct Gang {
    most: usize,
    work: Arc<Mutex<Work>>,
}

#[derive(Default)]
struct Work {
    tasks: VecDeque<Task>,
    threads: usize,
}

impl Gang {
    fn new(most: usize) -> Self {
        Self {
            most,
            work: Arc::default(),
        }
    }

    fn add(&self, task: Task) {
        let mut work = self.work.lock().unwrap_or_else(PoisonError::into_inner);
        work.tasks.push_back(task);
        if work.threads == self.most {
            return;
        }
        work.threads += 1;
        let work = self.work.clone();
        std::thread::spawn(move || {
            stop::leave_to_main();
            loop {
                let mut work = work.lock().unwrap_or_else(PoisonError::into_inner);
                let Some(task) = work.tasks.pop_front() else {
                    work.threads -= 1;
                    return;
                };
                drop(work);
                task();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn a_gang_does_every_task_and_never_more_than_its_most_at_once() {
        let gang = Gang::new(4);
        let (now, top) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (sender, ends) = channel();
        for n in 0..12 {
            let (now, top, sender) = (now.clone(), top.clone(), sender.clone());
            gang.add(Box::new(move || {
                top.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(20));
                now.fetch_sub(1, Ordering::SeqCst);
                sender.send(n).unwrap();
            }));
        }
        let mut done: Vec<i32> = ends.iter().take(12).collect();
        done.sort();
        assert_eq!(done, (0..12).collect::<Vec<_>>());
        assert_eq!(top.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn a_panic_of_a_thread_goes_on_in_the_main_one() {
        let dir = tempfile::tempdir().unwrap();
        let mut crew = Crew::new(&Home::at(dir.path()));
        let task = crew.task(0, || panic!("a bug"));
        crew.finds.add(task);
        assert!(catch_unwind(AssertUnwindSafe(|| crew.next().map(drop))).is_err());
    }
}
