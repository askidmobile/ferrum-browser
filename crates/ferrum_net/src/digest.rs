//! SHA-2, FIPS 180-4. Used for script integrity and public content digests.
//! Round constants are fractional cube roots of the first 80 primes.
//! SHA-256 uses their high words. The IVs use square roots.
const K: [u64; 80] = [
    0x428a2f98d728ae22,
    0x7137449123ef65cd,
    0xb5c0fbcfec4d3b2f,
    0xe9b5dba58189dbbc,
    0x3956c25bf348b538,
    0x59f111f1b605d019,
    0x923f82a4af194f9b,
    0xab1c5ed5da6d8118,
    0xd807aa98a3030242,
    0x12835b0145706fbe,
    0x243185be4ee4b28c,
    0x550c7dc3d5ffb4e2,
    0x72be5d74f27b896f,
    0x80deb1fe3b1696b1,
    0x9bdc06a725c71235,
    0xc19bf174cf692694,
    0xe49b69c19ef14ad2,
    0xefbe4786384f25e3,
    0x0fc19dc68b8cd5b5,
    0x240ca1cc77ac9c65,
    0x2de92c6f592b0275,
    0x4a7484aa6ea6e483,
    0x5cb0a9dcbd41fbd4,
    0x76f988da831153b5,
    0x983e5152ee66dfab,
    0xa831c66d2db43210,
    0xb00327c898fb213f,
    0xbf597fc7beef0ee4,
    0xc6e00bf33da88fc2,
    0xd5a79147930aa725,
    0x06ca6351e003826f,
    0x142929670a0e6e70,
    0x27b70a8546d22ffc,
    0x2e1b21385c26c926,
    0x4d2c6dfc5ac42aed,
    0x53380d139d95b3df,
    0x650a73548baf63de,
    0x766a0abb3c77b2a8,
    0x81c2c92e47edaee6,
    0x92722c851482353b,
    0xa2bfe8a14cf10364,
    0xa81a664bbc423001,
    0xc24b8b70d0f89791,
    0xc76c51a30654be30,
    0xd192e819d6ef5218,
    0xd69906245565a910,
    0xf40e35855771202a,
    0x106aa07032bbd1b8,
    0x19a4c116b8d2d0c8,
    0x1e376c085141ab53,
    0x2748774cdf8eeb99,
    0x34b0bcb5e19b48a8,
    0x391c0cb3c5c95a63,
    0x4ed8aa4ae3418acb,
    0x5b9cca4f7763e373,
    0x682e6ff3d6b2b8a3,
    0x748f82ee5defb2fc,
    0x78a5636f43172f60,
    0x84c87814a1f0ab72,
    0x8cc702081a6439ec,
    0x90befffa23631e28,
    0xa4506cebde82bde9,
    0xbef9a3f7b2c67915,
    0xc67178f2e372532b,
    0xca273eceea26619c,
    0xd186b8c721c0c207,
    0xeada7dd6cde0eb1e,
    0xf57d4f7fee6ed178,
    0x06f067aa72176fba,
    0x0a637dc5a2c898a6,
    0x113f9804bef90dae,
    0x1b710b35131c471b,
    0x28db77f523047d84,
    0x32caab7b40c72493,
    0x3c9ebe0a15c9bebc,
    0x431d67c49c100d4c,
    0x4cc5d4becb3e42b6,
    0x597f299cfc657e2a,
    0x5fcb6fab3ad6faec,
    0x6c44198c4a475817,
];
const IV: [u64; 16] = [
    0x6a09e667f3bcc908,
    0xbb67ae8584caa73b,
    0x3c6ef372fe94f82b,
    0xa54ff53a5f1d36f1,
    0x510e527fade682d1,
    0x9b05688c2b3e6c1f,
    0x1f83d9abfb41bd6b,
    0x5be0cd19137e2179,
    0xcbbb9d5dc1059ed8,
    0x629a292a367cd507,
    0x9159015a3070dd17,
    0x152fecd8f70e5939,
    0x67332667ffc00b31,
    0x8eb44a8768581511,
    0xdb0c2e0d64f98fa7,
    0x47b5481dbefa4fa4,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Sha2 {
    Sha256,
    Sha384,
    Sha512,
}

macro_rules! compress {
    ($func:ident, $t:ty,$rounds:literal,$shift:literal,
     $a:literal,$b:literal,$c:literal, $d:literal,$e:literal,$f:literal,
     $g:literal,$h:literal,$i:literal, $j:literal,$k:literal,$l:literal) => {
        fn $func(state:&mut [$t;8],data:&[u8]) {
            let mut words=[0 as $t;$rounds];
            for (part,word) in data.chunks_exact(size_of::<$t>()).zip(&mut words){
                *word=<$t>::from_be_bytes(part.try_into().unwrap());
            }
            for n in 16..$rounds{
                let x=words[n-15];let y=words[n-2];
                let s0=x.rotate_right($a)^x.rotate_right($b)^(x>>$c);
                let s1=y.rotate_right($d)^y.rotate_right($e)^(y>>$f);
                words[n]=words[n-16].wrapping_add(s0).wrapping_add(words[n-7]).wrapping_add(s1);
            }
            let [mut a,mut b,mut c,mut d,mut e,mut f,mut g,mut h]=*state;
            for (word,k) in words.into_iter().zip(K){
                let sum1=e.rotate_right($g)^e.rotate_right($h)^e.rotate_right($i);
                let sum0=a.rotate_right($j)^a.rotate_right($k)^a.rotate_right($l);
                let choose=(e&f)^(!e&g);
                let majority=(a&b)^(a&c)^(b&c);
                let t=h.wrapping_add(sum1).wrapping_add(choose)
                    .wrapping_add((k>>$shift) as $t).wrapping_add(word);
                (a,b,c,d,e,f,g,h)=(t.wrapping_add(sum0).wrapping_add(majority),a,b,c,d.wrapping_add(t),e,f,g);
            }
            for (dst,x) in state.iter_mut().zip([a,b,c,d,e,f,g,h]){*dst=dst.wrapping_add(x);}
        }
    }
}
compress!(
    round32, u32, 64, 32, 7, 18, 3, 17, 19, 10, 6, 11, 25, 2, 13, 22
);
compress!(
    round64, u64, 80, 0, 1, 8, 7, 19, 61, 6, 14, 18, 41, 28, 34, 39
);

fn blocks(input: &[u8], block: usize, mut round: impl FnMut(&[u8])) {
    let mut parts = input.chunks_exact(block);
    for bytes in parts.by_ref() {
        round(bytes);
    }
    let rem = parts.remainder();
    let mut tail = [0; 256];
    let count = if rem.len() + 1 + block / 8 <= block {
        block
    } else {
        block * 2
    };
    tail[..rem.len()].copy_from_slice(rem);
    tail[rem.len()] = 128;
    let length = (input.len() as u64).wrapping_mul(8).to_be_bytes();
    tail[count - 8..count].copy_from_slice(&length);
    for bytes in tail[..count].chunks_exact(block) {
        round(bytes);
    }
}

impl Sha2 {
    pub fn hash(self, input: &[u8]) -> Vec<u8> {
        if self == Self::Sha256 {
            let mut state = std::array::from_fn(|i| (IV[i] >> 32) as u32);
            blocks(input, 64, |b| round32(&mut state, b));
            state.into_iter().flat_map(u32::to_be_bytes).collect()
        } else {
            let start = if self == Self::Sha384 { 8 } else { 0 };
            let mut state = std::array::from_fn(|i| IV[start + i]);
            blocks(input, 128, |b| round64(&mut state, b));
            state
                .into_iter()
                .flat_map(u64::to_be_bytes)
                .take(self.size())
                .collect()
        }
    }
    pub fn size(self) -> usize {
        match self {
            Self::Sha256 => 32,
            Self::Sha384 => 48,
            Self::Sha512 => 64,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Sha256 => "sha256",
            Self::Sha384 => "sha384",
            Self::Sha512 => "sha512",
        }
    }
    pub fn parse(algorithm: &str) -> Option<Self> {
        [Self::Sha256, Self::Sha384, Self::Sha512]
            .into_iter()
            .find(|v| algorithm.eq_ignore_ascii_case(v.name()))
    }
}

/// Incremental SHA-2 state. Keyed constructions (HMAC, PBKDF2, HKDF)
/// clone a primed state instead of rehashing the padded key every time.
#[derive(Clone)]
pub struct Sha2Hasher {
    kind: Sha2,
    s32: [u32; 8],
    s64: [u64; 8],
    buf: [u8; 128],
    used: usize,
    total: u128,
}

impl Sha2Hasher {
    pub fn new(kind: Sha2) -> Self {
        let start = if kind == Sha2::Sha384 { 8 } else { 0 };
        Self {
            kind,
            s32: std::array::from_fn(|i| (IV[i] >> 32) as u32),
            s64: std::array::from_fn(|i| IV[start + i]),
            buf: [0; 128],
            used: 0,
            total: 0,
        }
    }
    pub fn block_size(&self) -> usize {
        if self.kind == Sha2::Sha256 { 64 } else { 128 }
    }
    fn compress(&mut self, block: &[u8]) {
        if self.kind == Sha2::Sha256 {
            round32(&mut self.s32, block);
        } else {
            round64(&mut self.s64, block);
        }
    }
    pub fn update(&mut self, mut data: &[u8]) {
        let size = self.block_size();
        self.total = self.total.wrapping_add(data.len() as u128);
        if self.used > 0 {
            let take = (size - self.used).min(data.len());
            self.buf[self.used..self.used + take].copy_from_slice(&data[..take]);
            self.used += take;
            data = &data[take..];
            if self.used < size {
                return;
            }
            let block = self.buf;
            self.compress(&block[..size]);
            self.used = 0;
        }
        let mut parts = data.chunks_exact(size);
        for block in parts.by_ref() {
            self.compress(block);
        }
        let rest = parts.remainder();
        self.buf[..rest.len()].copy_from_slice(rest);
        self.used = rest.len();
    }
    pub fn finish(mut self) -> Vec<u8> {
        let size = self.block_size();
        let field = size / 8;
        let bits = self.total.wrapping_mul(8);
        let mut tail = [0u8; 256];
        tail[0] = 0x80;
        let mut len = 1;
        while (self.used + len) % size != size - field {
            len += 1;
        }
        if field == 8 {
            tail[len..len + 8].copy_from_slice(&(bits as u64).to_be_bytes());
        } else {
            tail[len..len + 16].copy_from_slice(&bits.to_be_bytes());
        }
        self.update(&tail[..len + field]);
        let out = if self.kind == Sha2::Sha256 {
            self.s32.iter().flat_map(|w| w.to_be_bytes()).collect()
        } else {
            self.s64
                .iter()
                .flat_map(|w| w.to_be_bytes())
                .take(self.kind.size())
                .collect()
        };
        self.s32 = [0; 8];
        self.s64 = [0; 8];
        self.buf = [0; 128];
        out
    }
}

#[test]
fn incremental_hasher_matches_one_shot_for_split_inputs() {
    let data: Vec<u8> = (0..1000u32).map(|i| (i * 7 + 3) as u8).collect();
    for kind in [Sha2::Sha256, Sha2::Sha384, Sha2::Sha512] {
        for len in [0usize, 1, 55, 56, 63, 64, 111, 112, 127, 128, 129, 1000] {
            for split in [0, 1, len / 2, len.saturating_sub(1), len] {
                let split = split.min(len);
                let mut h = Sha2Hasher::new(kind);
                h.update(&data[..split]);
                h.update(&data[split..len]);
                assert_eq!(h.finish(), kind.hash(&data[..len]), "{kind:?} {len} {split}");
            }
        }
    }
}

#[test]
fn digests_match_reference_vectors_and_both_padding_cases() {
    for (algorithm, length, expected) in [
        (
            Sha2::Sha256,
            0,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        ),
        (
            Sha2::Sha256,
            55,
            "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318",
        ),
        (
            Sha2::Sha256,
            56,
            "b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a",
        ),
        (
            Sha2::Sha256,
            128,
            "6836cf13bac400e9105071cd6af47084dfacad4e5e302c94bfed24e013afb73e",
        ),
        (
            Sha2::Sha256,
            1000000,
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0",
        ),
        (
            Sha2::Sha384,
            0,
            "38b060a751ac96384cd9327eb1b1e36a21fdb71114be07434c0cc7bf63f6e1da274edebfe76f65fbd51ad2f14898b95b",
        ),
        (
            Sha2::Sha384,
            111,
            "3c37955051cb5c3026f94d551d5b5e2ac38d572ae4e07172085fed81f8466b8f90dc23a8ffcdea0b8d8e58e8fdacc80a",
        ),
        (
            Sha2::Sha384,
            112,
            "187d4e07cb306103c69967bf544d0dfbe9042577599c73c330abc0cb64c61236d5ed565ee19119d8c31779a38f791fcd",
        ),
        (
            Sha2::Sha384,
            128,
            "edb12730a366098b3b2beac75a3bef1b0969b15c48e2163c23d96994f8d1bef760c7e27f3c464d3829f56c0d53808b0b",
        ),
        (
            Sha2::Sha384,
            1000000,
            "9d0e1809716474cb086e834e310a4a1ced149e9c00f248527972cec5704c2a5b07b8b3dc38ecc4ebae97ddd87f3d8985",
        ),
        (
            Sha2::Sha512,
            0,
            "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e",
        ),
        (
            Sha2::Sha512,
            111,
            "fa9121c7b32b9e01733d034cfc78cbf67f926c7ed83e82200ef86818196921760b4beff48404df811b953828274461673c68d04e297b0eb7b2b4d60fc6b566a2",
        ),
        (
            Sha2::Sha512,
            112,
            "c01d080efd492776a1c43bd23dd99d0a2e626d481e16782e75d54c2503b5dc32bd05f0f1ba33e568b88fd2d970929b719ecbb152f58f130a407c8830604b70ca",
        ),
        (
            Sha2::Sha512,
            128,
            "b73d1929aa615934e61a871596b3f3b33359f42b8175602e89f7e06e5f658a243667807ed300314b95cacdd579f3e33abdfbe351909519a846d465c59582f321",
        ),
        (
            Sha2::Sha512,
            1000000,
            "e718483d0ce769644e2e42c7bc15b4638e1f98b13b2044285632a803afa973ebde0ff244877ea60a4cb0432ce577c31beb009c5c2c49aa2e4eadb217ad8cc09b",
        ),
    ] {
        let actual = algorithm
            .hash(&vec![b'a'; length])
            .into_iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        assert_eq!(actual, expected);
    }
}
