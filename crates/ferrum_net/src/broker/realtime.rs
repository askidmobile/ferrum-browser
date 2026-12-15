//! Live transports stay in the browser process, including cookies,
//! handshakes, retries and the inbound and outbound byte limits.
use super::{DENIED, DISCONNECTED, Network, Renderer, combine};
use crate::realtime::{Connection, Event, Kind, Request};
use ferrum_platform::ipc::{self, Decoder, Encoder, Service, Wire};
use ferrum_platform::{wire_enum, wire_fields};
use std::collections::HashMap;

impl Wire for Kind {
    fn write(&self, out: &mut Encoder) -> ipc::Result<()> {
        match self {
            Self::WebSocket(p) => {
                0u8.write(out)?;
                p.write(out)
            }
            Self::EventSource { with_credentials } => {
                1u8.write(out)?;
                with_credentials.write(out)
            }
        }
    }
    fn read(input: &mut Decoder<'_>) -> ipc::Result<Self> {
        match input.read::<u8>()? {
            0 => Ok(Self::WebSocket(input.read()?)),
            1 => Ok(Self::EventSource {
                with_credentials: input.read()?,
            }),
            _ => Err(ipc::invalid()),
        }
    }
}
impl Wire for Event {
    fn write(&self, out: &mut Encoder) -> ipc::Result<()> {
        match self {
            Self::Open { protocol } => {
                0u8.write(out)?;
                protocol.write(out)
            }
            Self::Message {
                event,
                data,
                id,
                origin,
            } => {
                1u8.write(out)?;
                event.write(out)?;
                data.write(out)?;
                id.write(out)?;
                origin.write(out)
            }
            Self::Binary(v) => {
                2u8.write(out)?;
                v.write(out)
            }
            Self::Retrying => 3u8.write(out),
            Self::Closed { code, reason } => {
                4u8.write(out)?;
                code.write(out)?;
                reason.write(out)
            }
            Self::Failed => 5u8.write(out),
        }
    }
    fn read(d: &mut Decoder<'_>) -> ipc::Result<Self> {
        Ok(match d.read::<u8>()? {
            0 => Self::Open {
                protocol: d.read()?,
            },
            1 => Self::Message {
                event: d.read()?,
                data: d.read()?,
                id: d.read()?,
                origin: d.read()?,
            },
            2 => Self::Binary(d.read()?),
            3 => Self::Retrying,
            4 => Self::Closed {
                code: d.read()?,
                reason: d.read()?,
            },
            5 => Self::Failed,
            _ => return Err(ipc::invalid()),
        })
    }
}
wire_fields!(Request {
    url,
    origin,
    csp,
    kind
});
enum Action {
    Start(Request),
    Poll,
    Buffered,
    Send(bool, Vec<u8>),
    Close(Option<u16>, String),
    Release,
}
wire_enum!(Action{0=>Start(req),1=>Poll,2=>Buffered,3=>Send(binary,data),4=>Close(code,reason),5=>Release});

pub(crate) struct RemoteConnection {
    remote: Renderer,
    id: u64,
}
impl RemoteConnection {
    pub(crate) fn start(remote: &Renderer, request: Request) -> Result<Self, String> {
        let id: Result<u64, String> = remote
            .peer
            .request(
                Service::Socket,
                &(remote.document, 0u64, Action::Start(request)),
            )
            .map_err(|_| DISCONNECTED)?;
        Ok(Self {
            remote: remote.clone(),
            id: id?,
        })
    }
    fn call<T: Wire>(&self, action: Action) -> ipc::Result<T> {
        self.remote
            .peer
            .request(Service::Socket, &(self.remote.document, self.id, action))
    }
    pub(crate) fn poll(&self) -> Option<Event> {
        self.call(Action::Poll).unwrap_or(Some(Event::Failed))
    }
    pub(crate) fn buffered(&self) -> usize {
        self.call(Action::Buffered).unwrap_or(0)
    }
    pub(crate) fn send(&self, binary: bool, bytes: Vec<u8>) -> bool {
        self.call(Action::Send(binary, bytes)).unwrap_or(false)
    }
    pub(crate) fn close(&self, code: Option<u16>, reason: String) {
        let _ = self.call::<bool>(Action::Close(code, reason));
    }
}
impl Drop for RemoteConnection {
    fn drop(&mut self) {
        let _ = self.call::<bool>(Action::Release);
    }
}

#[derive(Default)]
pub struct Sockets {
    next: u64,
    open: HashMap<u64, Connection>,
}
impl Sockets {
    pub fn handle(&mut self, net: &Network, bytes: &[u8]) -> ipc::Result<Vec<u8>> {
        let (doc, id, action) = <(u64, u64, Action)>::decode(bytes)?;
        let current = doc == net.document;
        let stream = self.open.get(&id).filter(|_| current);
        match action {
            Action::Start(mut req) => {
                let source = net.context().source(&req.origin).cloned();
                let reply = if let Some(policy) = source.filter(|_| current && self.open.len() < 64)
                {
                    combine(&mut req.csp, policy);
                    Connection::start(net.client_for(false), req).map(|s| {
                        self.next = self.next.wrapping_add(1);
                        self.open.insert(self.next, s);
                        self.next
                    })
                } else {
                    Err(String::from(DENIED))
                };
                reply.encode()
            }
            Action::Poll => stream
                .map_or(Some(Event::Failed), Connection::poll)
                .encode(),
            Action::Buffered => stream.map_or(0, Connection::buffered).encode(),
            Action::Send(binary, bytes) => stream.is_some_and(|c| c.send(binary, bytes)).encode(),
            Action::Close(code, reason) => {
                let valid = reason.len() <= 123
                    && code.is_none_or(|n| n == 1000 || (3000..=4999).contains(&n));
                if valid && let Some(c) = stream {
                    c.close(code, reason);
                }
                valid.encode()
            }
            Action::Release => (current && self.open.remove(&id).is_some()).encode(),
        }
    }
}
