//! Ordinary buffers remain local to the JS heap. SharedArrayBuffer
//! wrappers have independent identities and only share their data block.
//!
//! A shared block has stable demand-paged allocations for its entire lifetime
//! (backed by `ferrum_wasm::SharedBlock`). Every access, even a non-atomic JS
//! access, uses atomic words. No byte slice ever aliases an atomic.
use super::{JsVal, TypedKind};
pub(crate) use ferrum_wasm::SharedBlock;
use std::{
    cell::{Ref, RefCell, RefMut},
    ops::{Deref, Range},
    rc::Rc,
    sync::Arc,
};

#[derive(Clone)]
pub struct Storage(Backing);

#[derive(Clone)]
enum Backing {
    Local(Rc<RefCell<Vec<u8>>>),
    Shared {
        block: Rc<Arc<SharedBlock>>,
        /// Fixed byte length for `WebAssembly.Memory({ shared: true }).buffer`
        /// snapshots (old buffers keep their length after `memory.grow()`).
        fixed_len: Option<usize>,
    },
}

impl From<Vec<u8>> for Storage {
    fn from(bytes: Vec<u8>) -> Self {
        Self(Backing::Local(Rc::new(RefCell::new(bytes))))
    }
}

impl From<Rc<RefCell<Vec<u8>>>> for Storage {
    fn from(data: Rc<RefCell<Vec<u8>>>) -> Self {
        Self(Backing::Local(data))
    }
}

pub(crate) enum Read<'a> {
    Local(Ref<'a, Vec<u8>>),
    Shared(Vec<u8>),
}

impl Deref for Read<'_> {
    type Target = Vec<u8>;
    #[inline]
    fn deref(&self) -> &Vec<u8> {
        match self {
            Self::Local(r) => r,
            Self::Shared(r) => r,
        }
    }
}

impl Storage {
    pub(crate) fn shared(initial: usize, maximum: usize) -> Option<Self> {
        Some(Self::wrap(Arc::new(SharedBlock::allocate(
            initial, maximum,
        )?)))
    }

    pub(crate) fn wrap(block: Arc<SharedBlock>) -> Self {
        Self(Backing::Shared {
            block: Rc::new(block),
            fixed_len: None,
        })
    }

    pub(crate) fn wrap_fixed(block: Arc<SharedBlock>, byte_len: usize) -> Self {
        Self(Backing::Shared {
            block: Rc::new(block),
            fixed_len: Some(byte_len),
        })
    }

    #[inline]
    pub(crate) fn block(&self) -> Option<&Arc<SharedBlock>> {
        match &self.0 {
            Backing::Local(_) => None,
            Backing::Shared { block, .. } => Some(block),
        }
    }

    #[inline]
    pub(crate) fn fixed_len(&self) -> Option<usize> {
        match &self.0 {
            Backing::Local(_) => None,
            Backing::Shared { fixed_len, .. } => *fixed_len,
        }
    }

    #[inline]
    pub(crate) fn is_shared(&self) -> bool {
        matches!(self.0, Backing::Shared { .. })
    }

    #[inline]
    pub(crate) fn key(&self) -> *const () {
        match &self.0 {
            Backing::Local(l) => Rc::as_ptr(l).cast(),
            Backing::Shared { block, .. } => Rc::as_ptr(block).cast(),
        }
    }

    pub(crate) fn aliases(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Backing::Local(l), Backing::Local(r)) => Rc::ptr_eq(l, r),
            (Backing::Shared { block: l, .. }, Backing::Shared { block: r, .. }) => {
                Arc::ptr_eq(l, r)
            }
            _ => false,
        }
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        match &self.0 {
            Backing::Local(b) => b.borrow().len(),
            Backing::Shared {
                fixed_len: Some(n), ..
            } => *n,
            Backing::Shared {
                block,
                fixed_len: None,
            } => block.len(),
        }
    }

    // For algorithms consuming the entire buffer. Indexed accesses below
    // must never materialize a full copy of a shared block.
    pub(crate) fn borrow(&self) -> Read<'_> {
        match &self.0 {
            Backing::Local(b) => Read::Local(b.borrow()),
            Backing::Shared { .. } => Read::Shared(self.copy(0..self.len())),
        }
    }

    pub(crate) fn local_rc(&self) -> Option<&Rc<RefCell<Vec<u8>>>> {
        match &self.0 {
            Backing::Local(b) => Some(b),
            Backing::Shared { .. } => None,
        }
    }

    pub(crate) fn local_mut(&self) -> RefMut<'_, Vec<u8>> {
        let Backing::Local(b) = &self.0 else {
            unreachable!("validated ordinary ArrayBuffer")
        };
        b.borrow_mut()
    }

    pub(crate) fn copy(&self, r: Range<usize>) -> Vec<u8> {
        match &self.0 {
            Backing::Local(b) => b.borrow()[r].to_vec(),
            Backing::Shared { block, .. } => {
                let mut data = vec![0; r.len()];
                block.read(r.start, &mut data);
                data
            }
        }
    }

    #[inline]
    pub(crate) fn read(&self, at: usize, dst: &mut [u8]) {
        match &self.0 {
            Backing::Local(b) => dst.copy_from_slice(&b.borrow()[at..at + dst.len()]),
            Backing::Shared { block, .. } => block.read(at, dst),
        }
    }

    #[inline]
    pub(crate) fn write(&self, at: usize, src: &[u8]) {
        match &self.0 {
            Backing::Local(b) => b.borrow_mut()[at..at + src.len()].copy_from_slice(src),
            Backing::Shared { block, .. } => block.write(at, src),
        }
    }

    /// Read and validate in a single borrow. A detached local buffer has
    /// zero bytes, so there is no need for a registry lookup on a miss.
    #[inline]
    pub(crate) fn indexed(
        &self,
        kind: TypedKind,
        off: usize,
        fixed: Option<usize>,
        i: usize,
    ) -> JsVal {
        let width = kind.bytes_per_element();
        let valid = |len: usize| {
            let available = len.saturating_sub(off);
            let n = fixed.unwrap_or(available);
            n <= available && i < n / width
        };
        match &self.0 {
            Backing::Local(data) => {
                let raw = data.borrow();
                if valid(raw.len()) {
                    kind.decode(&raw, off, i)
                } else {
                    JsVal::Undefined
                }
            }
            Backing::Shared { block, fixed_len } => {
                let cur_len = fixed_len.unwrap_or_else(|| block.len());
                if !valid(cur_len) {
                    return JsVal::Undefined;
                }
                let bytes = block.load(off + i * width, width).to_le_bytes();
                kind.decode(&bytes, 0, 0)
            }
        }
    }

    #[inline]
    pub(crate) fn element(&self, kind: TypedKind, off: usize, i: usize) -> JsVal {
        match &self.0 {
            Backing::Local(b) => kind.decode(&b.borrow(), off, i),
            Backing::Shared { block, .. } => {
                let width = kind.bytes_per_element();
                kind.decode(&block.load(off + i * width, width).to_le_bytes(), 0, 0)
            }
        }
    }

    #[inline]
    pub(crate) fn store(&self, kind: TypedKind, off: usize, i: usize, bytes: &[u8; 8]) {
        let width = kind.bytes_per_element();
        self.write(off + i * width, &bytes[..width]);
    }

    // The operation is pure and can be retried on the shared path.
    #[inline]
    pub(crate) fn update(&self, at: usize, width: usize, f: impl Fn(u64) -> u64) -> u64 {
        match &self.0 {
            Backing::Local(b) => {
                let mut bytes = b.borrow_mut();
                let mut raw = [0; 8];
                raw[..width].copy_from_slice(&bytes[at..at + width]);
                let value = u64::from_le_bytes(raw);
                bytes[at..at + width].copy_from_slice(&f(value).to_le_bytes()[..width]);
                value
            }
            Backing::Shared { block, .. } => block.update(at, width, f),
        }
    }

    pub(crate) fn copy_within(&self, r: Range<usize>, at: usize) {
        match &self.0 {
            Backing::Local(b) => b.borrow_mut().copy_within(r, at),
            Backing::Shared { .. } => self.write(at, &self.copy(r)),
        }
    }

    // The caller replaces the whole range without invoking any script.
    pub(crate) fn edit(&self, r: Range<usize>, f: impl FnOnce(&mut [u8])) {
        match &self.0 {
            Backing::Local(b) => f(&mut b.borrow_mut()[r]),
            Backing::Shared { block, .. } => {
                let mut data = self.copy(r.clone());
                f(&mut data);
                block.write(r.start, &data)
            }
        }
    }
}
