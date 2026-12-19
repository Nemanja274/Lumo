//! Zamena za librqbit-sha1-wrapper: isti API, čist Rust (RustCrypto sha1/sha2 — koriste SHA
//! instrukcije procesora kad postoje: SHA-NI na x86, SHA ekstenzije na ARMv8).

pub trait ISha1 {
    fn new() -> Self;
    fn update(&mut self, buf: &[u8]);
    fn finish(self) -> [u8; 20];
}

/// SHA-256 za BEP 52 (BitTorrent v2).
pub trait ISha256 {
    fn new() -> Self;
    fn update(&mut self, buf: &[u8]);
    fn finish(self) -> [u8; 32];

    fn finish_id32(self) -> [u8; 32]
    where
        Self: Sized,
    {
        self.finish()
    }
}

pub struct Sha1(sha1::Sha1);

impl ISha1 for Sha1 {
    fn new() -> Self {
        use sha1::Digest;
        Sha1(sha1::Sha1::new())
    }
    fn update(&mut self, buf: &[u8]) {
        use sha1::Digest;
        self.0.update(buf);
    }
    fn finish(self) -> [u8; 20] {
        use sha1::Digest;
        self.0.finalize().into()
    }
}

pub struct Sha256(sha2::Sha256);

impl ISha256 for Sha256 {
    fn new() -> Self {
        use sha2::Digest;
        Sha256(sha2::Sha256::new())
    }
    fn update(&mut self, buf: &[u8]) {
        use sha2::Digest;
        self.0.update(buf);
    }
    fn finish(self) -> [u8; 32] {
        use sha2::Digest;
        self.0.finalize().into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn vectors() {
        let mut h = <Sha1 as ISha1>::new();
        ISha1::update(&mut h, b"abc");
        assert_eq!(hex(&ISha1::finish(h)), "a9993e364706816aba3e25717850c26c9cd0d89d");
        let mut h = <Sha256 as ISha256>::new();
        ISha256::update(&mut h, b"");
        assert_eq!(hex(&ISha256::finish(h)), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    }
    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }
}
