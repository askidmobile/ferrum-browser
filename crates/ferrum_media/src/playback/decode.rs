//! The transform and its COM apartment stay on a single decode thread. The
//! presentation clock can continue handing already-decoded pictures to the
//! compositor while the transform opens a new representation or reads bytes.
use super::*;
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};

const STOPPED: &str = "Video decoder stopped";

enum Command {
    Read {
        source: SourceHandle,
        final_stream: bool,
        reuse: Vec<u8>,
        notify: bool,
    },
    Jump(usize),
    Refresh(Arc<Track>),
}

pub(super) struct Decoded {
    pub sample: Option<Sample>,
    pub spare: Vec<u8>,
    pub final_stream: bool,
}

enum Reply {
    Ready(bool),
    Picture(Decoded),
}

struct Output {
    reply: Reply,
    index: usize,
    description: u8,
    in_decoder: usize,
}

fn process(stream: &mut Stream, cmd: Command) -> Res<Output> {
    let reply = match cmd {
        Command::Read {
            mut source,
            final_stream,
            mut reuse,
            ..
        } => {
            let sample = stream.next_into(&mut source, final_stream, &mut reuse)?;
            Reply::Picture(Decoded {
                sample,
                spare: reuse,
                final_stream,
            })
        }
        Command::Jump(index) => {
            stream.jump_to_frame(index)?;
            Reply::Ready(true)
        }
        Command::Refresh(track) => {
            let continued = refresh_stream(Some(stream), &track);
            if !continued {
                *stream = Stream::open_after(track, stream.codec.take())?;
            }
            Reply::Ready(continued)
        }
    };
    Ok(Output {
        reply,
        index: stream.index,
        description: stream.description,
        in_decoder: stream.in_decoder,
    })
}

/// There is at most one in-flight read. The presentation thread owns the
/// bounded lookahead queue. Control operations retire that read first, so a
/// seek can never be followed by a picture from the old decoder cursor.
pub(super) struct Reader {
    pub track: Arc<Track>,
    pub index: usize,
    pub description: u8,
    pub in_decoder: usize,
    pub pending: bool,
    commands: Option<SyncSender<Command>>,
    results: Receiver<Res<Output>>,
    thread: Option<JoinHandle<()>>,
}

impl Reader {
    pub fn open(track: Arc<Track>, wake: WakeSignal) -> Res<Self> {
        let (send, commands) = mpsc::sync_channel(1);
        let (output, results) = mpsc::sync_channel(1);
        let initial = Arc::clone(&track);
        let thread = thread::Builder::new()
            .name("ferrum-video-decode".into())
            .stack_size(4 * 1024 * 1024)
            .spawn(move || {
                let mut stream = match Stream::open(initial) {
                    Ok(stream) => stream,
                    Err(e) => {
                        let _ = output.send(Err(e));
                        return;
                    }
                };
                let ready = Output {
                    index: stream.index,
                    description: stream.description,
                    in_decoder: 0,
                    reply: Reply::Ready(true),
                };
                if output.send(Ok(ready)).is_err() {
                    return;
                }
                while let Ok(cmd) = commands.recv() {
                    let notify = matches!(cmd, Command::Read { notify: true, .. });
                    let result = process(&mut stream, cmd);
                    let failed = result.is_err();
                    if output.send(result).is_err() {
                        break;
                    }
                    if notify {
                        wake.wake();
                    }
                    if failed {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        let ready = results.recv().map_err(|_| STOPPED)??;
        Ok(Self {
            track,
            index: ready.index,
            description: ready.description,
            in_decoder: 0,
            pending: false,
            commands: Some(send),
            results,
            thread: Some(thread),
        })
    }

    fn send(&mut self, cmd: Command) -> Res<()> {
        if self.pending {
            return Err("Video read already pending".into());
        }
        self.commands
            .as_ref()
            .ok_or(STOPPED)?
            .send(cmd)
            .map_err(|_| STOPPED.to_string())
    }

    fn receive(&mut self, wait: bool) -> Res<Option<Reply>> {
        let out = if wait {
            self.results.recv().map_err(|_| STOPPED)??
        } else {
            match self.results.try_recv() {
                Ok(result) => result?,
                Err(TryRecvError::Empty) => return Ok(None),
                Err(TryRecvError::Disconnected) => return Err(STOPPED.into()),
            }
        };
        self.index = out.index;
        self.description = out.description;
        self.in_decoder = out.in_decoder;
        Ok(Some(out.reply))
    }

    pub fn read(
        &mut self,
        source: &SourceHandle,
        final_stream: bool,
        reuse: Vec<u8>,
        notify: bool,
    ) -> Res<()> {
        self.send(Command::Read {
            source: source.clone(),
            final_stream,
            reuse,
            notify,
        })?;
        self.pending = true;
        Ok(())
    }

    pub fn take(&mut self, wait: bool) -> Res<Option<Decoded>> {
        if !self.pending {
            return Ok(None);
        }
        match self.receive(wait)? {
            Some(Reply::Picture(decoded)) => {
                self.pending = false;
                Ok(Some(decoded))
            }
            None => Ok(None),
            _ => Err(INVALID.into()),
        }
    }

    pub fn jump_to_frame(&mut self, index: usize) -> Res<()> {
        self.send(Command::Jump(index))?;
        match self.receive(true)? {
            Some(Reply::Ready(_)) => Ok(()),
            _ => Err(INVALID.into()),
        }
    }

    pub fn refresh(&mut self, track: Arc<Track>) -> Res<bool> {
        self.send(Command::Refresh(Arc::clone(&track)))?;
        match self.receive(true)? {
            Some(Reply::Ready(continued)) => {
                self.track = track;
                Ok(continued)
            }
            _ => Err(INVALID.into()),
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.commands.take();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}
