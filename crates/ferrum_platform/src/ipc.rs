//! Length-delimited messages between Ferrum's own same-build processes.
//! Only value types cross this boundary. No pointers, handles, paths or
//! language-level object layouts are interpreted by the other process.
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::sync::{Arc, Weak};

pub type Result<T> = io::Result<T>;
/// A 64 MiB HTTP response plus the URL, headers and envelope.
pub const MAX_PACKET: usize = 72 * 1024 * 1024;
const MAX_ITEMS: usize = 262_144;
const MAGIC: [u8; 4] = *b"FRM1";

pub fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Invalid Ferrum IPC message")
}

#[derive(Default)]
pub struct Encoder(Vec<u8>);
impl Encoder {
    /// Preallocate a bounded estimate for large payloads without zeroing
    /// the buffer or growing through multiple transient copies.
    pub fn reserve(&mut self, n:usize)->Result<()>{
        if n>MAX_PACKET - self.0.len(){return Err(invalid())}
        self.0.try_reserve_exact(n).map_err(|_|invalid())
    }
    pub fn put(&mut self, bytes: &[u8]) -> Result<()> {
        if bytes.len() > MAX_PACKET - self.0.len() {
            return Err(invalid());
        }
        self.0.try_reserve(bytes.len()).map_err(|_| invalid())?;
        self.0.extend_from_slice(bytes);
        Ok(())
    }
    pub fn blob(&mut self, bytes: &[u8]) -> Result<()> {
        let count = u32::try_from(bytes.len()).map_err(|_| invalid())?;
        count.write(self)?;
        self.put(bytes)
    }
    pub fn finish(self) -> Vec<u8> {
        self.0
    }
}

pub struct Decoder<'a> {
    data: &'a [u8],
    items: usize,
    budget: usize,
}
impl<'a> Decoder<'a> {
    pub fn new(data: &'a [u8]) -> Result<Self> {
        if data.len() > MAX_PACKET {
            return Err(invalid());
        }
        Ok(Self {
            data,
            items: MAX_ITEMS,
            budget: MAX_PACKET + 16 * 1024 * 1024,
        })
    }
    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (front, rest) = self.data.split_at_checked(n).ok_or_else(invalid)?;
        self.data = rest;
        Ok(front)
    }
    pub fn blob(&mut self, limit: usize) -> Result<&'a [u8]> {
        let n = u32::read(self)? as usize;
        if n > limit {
            return Err(invalid());
        }
        self.charge(n)?;
        self.take(n)
    }
    pub fn string(&mut self, max: usize) -> Result<String> {
        Ok(std::str::from_utf8(self.blob(max)?)
            .map_err(|_| invalid())?
            .to_owned())
    }
    pub fn read<T: Wire>(&mut self) -> Result<T> {
        T::read(self)
    }
    pub fn is_empty(&self)->bool{self.data.is_empty()}
    pub fn end(self) -> Result<()> {
        if self.data.is_empty() {
            Ok(())
        } else {
            Err(invalid())
        }
    }
    fn charge(&mut self, amount: usize) -> Result<()> {
        self.budget = self.budget.checked_sub(amount).ok_or_else(invalid)?;
        Ok(())
    }
    fn sequence<T>(&mut self) -> Result<usize> {
        let count = u32::read(self)? as usize;
        // Every list element in this protocol consumes at least one byte.
        if count > self.data.len() {
            return Err(invalid());
        }
        self.items = self.items.checked_sub(count).ok_or_else(invalid)?;
        self.charge(count.saturating_mul(size_of::<T>()))?;
        Ok(count)
    }
}

/// Only implement on non-recursive types, or give the decoder an explicit
/// nesting limit. Enums use fixed wire tags, never transmuted discriminants.
pub trait Wire: Sized {
    fn write(&self, out: &mut Encoder) -> Result<()>;
    fn read(input: &mut Decoder<'_>) -> Result<Self>;
    fn encode(&self) -> Result<Vec<u8>> {
        let mut out = Encoder::default();
        self.write(&mut out)?;
        Ok(out.finish())
    }
    fn decode(data: &[u8]) -> Result<Self> {
        let mut input = Decoder::new(data)?;
        let value = Self::read(&mut input)?;
        input.end()?;
        Ok(value)
    }
    fn write_slice(slice: &[Self], out: &mut Encoder) -> Result<()> {
        if slice.len() > MAX_ITEMS {
            return Err(invalid());
        }
        (slice.len() as u32).write(out)?;
        for v in slice {
            v.write(out)?;
        }
        Ok(())
    }
    fn read_vec(input: &mut Decoder<'_>) -> Result<Vec<Self>> {
        let count = input.sequence::<Self>()?;
        let mut data = Vec::new();
        data.try_reserve_exact(count).map_err(|_| invalid())?;
        for _ in 0..count {
            data.push(Self::read(input)?);
        }
        Ok(data)
    }
}

macro_rules! number {
    ($($ty:ty),*)=>{$(
        impl Wire for $ty {
            fn write(&self,out:&mut Encoder)->Result<()>{out.put(&self.to_le_bytes())}
            fn read(input:&mut Decoder<'_>)->Result<Self>{
                let bytes=input.take(size_of::<Self>())?.try_into().map_err(|_|invalid())?;
                Ok(Self::from_le_bytes(bytes))
            }
        }
    )*}
}
number!(u16, u32, u64, i16, i32, i64);

impl Wire for u8 {
    fn write(&self, out: &mut Encoder) -> Result<()> {
        out.put(&[*self])
    }
    fn read(input: &mut Decoder<'_>) -> Result<Self> {
        Ok(input.take(1)?[0])
    }
    fn write_slice(slice: &[Self], out: &mut Encoder) -> Result<()> {
        out.blob(slice)
    }
    fn read_vec(input: &mut Decoder<'_>) -> Result<Vec<Self>> {
        Ok(input.blob(MAX_PACKET)?.to_vec())
    }
}
impl Wire for usize {
    fn write(&self, out: &mut Encoder) -> Result<()> {
        (*self as u64).write(out)
    }
    fn read(input: &mut Decoder<'_>) -> Result<Self> {
        usize::try_from(u64::read(input)?).map_err(|_| invalid())
    }
}
impl Wire for f32 {
    fn write(&self, out: &mut Encoder) -> Result<()> {
        if !self.is_finite() {
            return Err(invalid());
        }
        self.to_bits().write(out)
    }
    fn read(input: &mut Decoder<'_>) -> Result<Self> {
        let n = Self::from_bits(input.read()?);
        n.is_finite().then_some(n).ok_or_else(invalid)
    }
}
// JavaScript structured clones preserve NaN, infinities and negative zero.
// Screen coordinates instead use the finite-only f32 decoder above.
impl Wire for f64 {
    fn write(&self, out: &mut Encoder) -> Result<()> {
        self.to_bits().write(out)
    }
    fn read(input: &mut Decoder<'_>) -> Result<Self> {
        Ok(Self::from_bits(input.read()?))
    }
}
impl Wire for Box<[u16]> {
    fn write(&self, out: &mut Encoder) -> Result<()> {
        if self.len() > MAX_PACKET / 2 {
            return Err(invalid());
        }
        ((self.len() * 2) as u32).write(out)?;
        for v in self.iter() {
            v.write(out)?;
        }
        Ok(())
    }
    fn read(input: &mut Decoder<'_>) -> Result<Self> {
        let bytes = input.blob(MAX_PACKET)?;
        if bytes.len() % 2 != 0 {
            return Err(invalid());
        }
        Ok(bytes
            .chunks_exact(2)
            .map(|v| u16::from_le_bytes([v[0], v[1]]))
            .collect())
    }
}
impl Wire for char {
    fn write(&self, out: &mut Encoder) -> Result<()> {
        (*self as u32).write(out)
    }
    fn read(input: &mut Decoder<'_>) -> Result<Self> {
        char::from_u32(input.read()?).ok_or_else(invalid)
    }
}
impl Wire for bool {
    fn write(&self, out: &mut Encoder) -> Result<()> {
        u8::from(*self).write(out)
    }
    fn read(input: &mut Decoder<'_>) -> Result<Self> {
        match u8::read(input)? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(invalid()),
        }
    }
}
impl Wire for String {
    fn write(&self, out: &mut Encoder) -> Result<()> {
        out.blob(self.as_bytes())
    }
    fn read(input: &mut Decoder<'_>) -> Result<Self> {
        input.string(MAX_PACKET)
    }
}
impl<T: Wire> Wire for Box<T> {
    fn write(&self, out: &mut Encoder) -> Result<()> {
        (**self).write(out)
    }
    fn read(input: &mut Decoder<'_>) -> Result<Self> {
        Ok(Box::new(input.read()?))
    }
}
impl<T: Wire> Wire for Vec<T> {
    fn write(&self, out: &mut Encoder) -> Result<()> {
        T::write_slice(self, out)
    }
    fn read(input: &mut Decoder<'_>) -> Result<Self> {
        T::read_vec(input)
    }
}
impl<T: Wire> Wire for VecDeque<T> {
    fn write(&self, out: &mut Encoder) -> Result<()> {
        if self.len() > MAX_ITEMS {
            return Err(invalid());
        }
        (self.len() as u32).write(out)?;
        for v in self {
            v.write(out)?;
        }
        Ok(())
    }
    fn read(input: &mut Decoder<'_>) -> Result<Self> {
        let count = input.sequence::<T>()?;
        (0..count).map(|_| T::read(input)).collect()
    }
}
impl<T: Wire> Wire for Option<T> {
    fn write(&self, out: &mut Encoder) -> Result<()> {
        self.is_some().write(out)?;
        if let Some(v) = self {
            v.write(out)?;
        }
        Ok(())
    }
    fn read(input: &mut Decoder<'_>) -> Result<Self> {
        bool::read(input)?.then(|| input.read()).transpose()
    }
}
impl<T: Wire, E: Wire> Wire for std::result::Result<T, E> {
    fn write(&self, out: &mut Encoder) -> Result<()> {
        self.is_ok().write(out)?;
        match self {
            Ok(v) => v.write(out),
            Err(e) => e.write(out),
        }
    }
    fn read(input: &mut Decoder<'_>) -> Result<Self> {
        Ok(if input.read::<bool>()? {
            Ok(input.read()?)
        } else {
            Err(input.read()?)
        })
    }
}
macro_rules! tuple{
    ($($n:tt $t:ident),+)=> {
        impl<$($t:Wire),+> Wire for ($($t,)+){
            fn write(&self,out:&mut Encoder)->Result<()>{$(self.$n.write(out)?;)+Ok(())}
            fn read(input:&mut Decoder<'_>)->Result<Self>{Ok(($(<$t>::read(input)?,)+))}
        }
    }
}
tuple!(0 A,1 B);
tuple!(0 A,1 B,2 C);
tuple!(0 A,1 B,2 C,3 D);
tuple!(0 A,1 B,2 C,3 D,4 E);

#[macro_export]
macro_rules! wire_fields {
    ($ty:ty {$($name:ident),+ $(,)?})=>{
        impl $crate::ipc::Wire for $ty {
            fn write(&self,out:&mut $crate::ipc::Encoder)->$crate::ipc::Result<()>{
                $($crate::ipc::Wire::write(&self.$name,out)?;)+
                Ok(())
            }
            fn read(input:&mut $crate::ipc::Decoder<'_>)->$crate::ipc::Result<Self>{
                Ok(Self{$($name:input.read()?,)+})
            }
        }
    }
}

#[macro_export]
macro_rules! wire_enum {
    ($ty:ty {$($tag:literal => $name:ident $(($($arg:ident),+))?),+ $(,)?})=>{
        impl $crate::ipc::Wire for $ty {
            fn write(&self,out:&mut $crate::ipc::Encoder)->$crate::ipc::Result<()>{
                match self {
                    $(Self::$name $(($($arg),+))? => {
                        $crate::ipc::Wire::write(&($tag as u8),out)?;
                        $($($crate::ipc::Wire::write($arg,out)?;)+)?
                    })+
                }
                Ok(())
            }
            fn read(input:&mut $crate::ipc::Decoder<'_>)->$crate::ipc::Result<Self>{
                match input.read::<u8>()? {
                    $($tag=>Ok(Self::$name $(( $( {let $arg=input.read()?; $arg} ),+ ))?),)+
                    _=>Err($crate::ipc::invalid())
                }
            }
        }
    }
}

wire_enum!(crate::CursorIcon {0=>Default,1=>Pointer,2=>Text,3=>Crosshair,4=>ResizeNS,5=>ResizeEW,6=>Wait});
wire_enum!(crate::MouseButton {0=>Left,1=>Middle,2=>Right});
wire_fields!(crate::Modifiers { ctrl, shift, alt });
wire_enum!(crate::Key {
    0=>Backspace,1=>Tab,2=>Enter,3=>Escape,4=>Space,5=>PageUp,6=>PageDown,
    7=>End,8=>Home,9=>Left,10=>Up,11=>Right,12=>Down,13=>Insert,14=>Delete,
    15=>F1,16=>F2,17=>F3,18=>F4,19=>F5,20=>F6,21=>F7,22=>F8,23=>F9,24=>F10,
    25=>F11,26=>F12,27=>Plus,28=>Minus,29=>Char(c),30=>Unknown(code)
});

/// Fixed packet header followed by one bounded, fully consumed payload.
pub struct Packet {
    pub tag: u8,
    pub id: u64,
    pub bytes: Vec<u8>,
}
impl Packet {
    pub fn new(tag: u8, id: u64, body: &impl Wire) -> Result<Self> {
        Ok(Self {
            tag,
            id,
            bytes: body.encode()?,
        })
    }
    pub fn send(&self, out: &mut impl Write) -> Result<()> {
        if self.bytes.len() > MAX_PACKET {
            return Err(invalid());
        }
        let mut head = [0; 17];
        head[..4].copy_from_slice(&MAGIC);
        head[4] = self.tag;
        head[5..13].copy_from_slice(&self.id.to_le_bytes());
        head[13..].copy_from_slice(&(self.bytes.len() as u32).to_le_bytes());
        out.write_all(&head)?;
        out.write_all(&self.bytes)?;
        out.flush()
    }
    pub fn receive(input: &mut impl Read) -> Result<Self> {
        let mut head = [0; 17];
        input.read_exact(&mut head)?;
        if head[..4] != MAGIC {
            return Err(invalid());
        }
        let id = u64::from_le_bytes(head[5..13].try_into().unwrap());
        let len = u32::from_le_bytes(head[13..].try_into().unwrap()) as usize;
        if len > MAX_PACKET {
            return Err(invalid());
        }
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(len).map_err(|_| invalid())?;
        bytes.resize(len, 0);
        input.read_exact(&mut bytes)?;
        Ok(Self {
            tag: head[4],
            id,
            bytes,
        })
    }
}

/// The renderer can request only a fixed service provided by the browser.
/// Navigation and painting use a separate stream of asynchronous packets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Service {
    Http,
    Cookie,
    Socket,
    Storage,
    Indexed,
    Channel,
    Internal,
    Visit,
    Clipboard,
    Gamepad,
    Attachment,
    Begin,
    History,
}
wire_enum!(Service {1=>Http,2=>Cookie,3=>Socket,4=>Storage,5=>Channel,6=>Internal,7=>Visit,8=>Clipboard,9=>Attachment,10=>Begin,11=>History,12=>Indexed,13=>Gamepad});
/// Optional ordered intermediate packets for an in-flight RPC. Implementations
/// run on the pipe reader: they must neither block on RPC nor run script.
pub type Progress = Arc<dyn Fn(&[u8]) -> bool + Send + Sync>;
/// Local observations only. The lifetime token is never serialized or
/// retained strongly by the worker that is waiting for its reply.
#[derive(Default)]
pub struct RequestOptions {
    pub progress: Option<Progress>,
    pub lifetime: Option<Weak<()>>,
}
type Call = dyn Fn(Service, Vec<u8>, RequestOptions) -> Result<Vec<u8>> + Send + Sync;
#[derive(Clone)]
pub struct Peer(Arc<Call>);
impl Peer {
    pub fn new(call: impl Fn(Service, Vec<u8>) -> Result<Vec<u8>> + Send + Sync + 'static) -> Self {
        Self::with_progress(move |kind, data, _| call(kind, data))
    }
    pub fn with_progress(
        call: impl Fn(Service, Vec<u8>, Option<Progress>) -> Result<Vec<u8>> + Send + Sync + 'static,
    ) -> Self {
        Self::with_options(move |kind, bytes, options| call(kind, bytes, options.progress))
    }
    pub fn with_options(
        call: impl Fn(Service, Vec<u8>, RequestOptions) -> Result<Vec<u8>> + Send + Sync + 'static,
    ) -> Self {
        Self(Arc::new(call))
    }
    pub fn request<T: Wire>(&self, service: Service, body: &impl Wire) -> Result<T> {
        self.request_with_progress(service, body, None)
    }
    pub fn request_with_progress<T: Wire>(
        &self, service: Service, body: &impl Wire, progress: Option<Progress>,
    ) -> Result<T> {
        self.request_with_options(service, body, RequestOptions { progress, lifetime: None })
    }
    pub fn request_with_options<T: Wire>(
        &self, service: Service, body: &impl Wire, options: RequestOptions,
    ) -> Result<T> {
        T::decode(&(self.0)(service, body.encode()?, options)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fixed_packets_are_bounded_and_read_independently() {
        let mut bytes = vec![];
        for id in 0..2 {
            Packet::new(
                2,
                id,
                &(true, Some(String::from("ёж 🦀")), vec![3u8; 800_000]),
            )
            .unwrap()
            .send(&mut bytes)
            .unwrap();
        }
        let mut input = bytes.as_slice();
        for id in 0..2 {
            let p = Packet::receive(&mut input).unwrap();
            assert_eq!((p.id, p.tag), (id, 2));
            let data = <(bool, Option<String>, Vec<u8>)>::decode(&p.bytes).unwrap();
            assert_eq!(data, (true, Some("ёж 🦀".into()), vec![3; 800_000]));
        }
        assert!(input.is_empty());
        for len in [0, 1, 4, 16, 17, 18, 800000] {
            assert!(Packet::receive(&mut &bytes[..len]).is_err());
        }
        bytes[13..17].fill(255);
        assert!(Packet::receive(&mut &bytes[..]).is_err());
    }
    #[test]
    fn invalid_messages_do_not_construct_values() {
        assert!(crate::Key::decode(&[250]).is_err());
        assert!(char::decode(&0xd800u32.to_le_bytes()).is_err());
        assert!(f32::decode(&f32::INFINITY.to_le_bytes()).is_err());
        assert!(bool::decode(&[3]).is_err());
        assert!(Vec::<Vec<String>>::decode(&[0xff; 16]).is_err());
        assert!(u8::decode(&[1, 2]).is_err());
        assert!(String::decode(&[1, 0, 0, 0, 255]).is_err());
        for key in [
            crate::Key::Char('ф'),
            crate::Key::Insert,
            crate::Key::Unknown(65535),
        ] {
            assert_eq!(crate::Key::decode(&key.encode().unwrap()).unwrap(), key);
        }
    }
}
