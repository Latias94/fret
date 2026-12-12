use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};

use kqueue::{EventData, EventFilter, FilterFlag, Ident, Watcher};

#[derive(Debug)]
pub(super) struct AtomicSaveWatch {
    changed: Arc<AtomicBool>,
    stop: Option<UnixStream>,
    thread: Option<JoinHandle<()>>,
}

impl AtomicSaveWatch {
    pub(super) fn new(root: &Path, wake: impl Fn() + Send + 'static) -> io::Result<Self> {
        let directory = File::open(root)?;
        let (stop, stopped) = UnixStream::pair()?;
        let mut watcher = Watcher::new()?;
        watcher.add_file(
            &directory,
            EventFilter::EVFILT_VNODE,
            FilterFlag::NOTE_WRITE,
        )?;
        watcher.add_fd(
            stopped.as_raw_fd(),
            EventFilter::EVFILT_READ,
            FilterFlag::empty(),
        )?;
        watcher.watch()?;

        let changed = Arc::new(AtomicBool::new(false));
        let thread_changed = Arc::clone(&changed);
        let thread = thread::Builder::new()
            .name("fret-atomic-save".into())
            .spawn(move || {
                while let Some(event) = watcher.poll_forever(None) {
                    match event {
                        kqueue::Event {
                            ident: Ident::Fd(fd),
                            data: EventData::Vnode(_),
                        } if fd == directory.as_raw_fd() => {
                            thread_changed.store(true, Ordering::Release);
                            wake();
                        }
                        _ if event.ident == Ident::Fd(stopped.as_raw_fd()) => break,
                        kqueue::Event {
                            data: EventData::Error(_),
                            ..
                        } => break,
                        _ => {}
                    }
                }
            })?;
        Ok(Self {
            changed,
            stop: Some(stop),
            thread: Some(thread),
        })
    }

    pub(super) fn take_changed(&self) -> bool {
        self.changed.swap(false, Ordering::AcqRel)
    }
}

impl Drop for AtomicSaveWatch {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
