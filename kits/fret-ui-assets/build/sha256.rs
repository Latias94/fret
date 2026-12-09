pub use fret_data::sha256_digest as digest;

pub fn hex(digest: [u8; 32]) -> String {
    const DIGITS: &[u8] = b"0123456789abcdef";
    let mut output = String::with_capacity(64);
    for byte in digest {
        output.push(char::from(DIGITS[usize::from(byte >> 4)]));
        output.push(char::from(DIGITS[usize::from(byte & 0xf)]));
    }
    output
}

pub fn revision(digest: [u8; 32]) -> u64 {
    u64::from_be_bytes(*digest.first_chunk().expect("SHA-256 has 32 bytes"))
}
