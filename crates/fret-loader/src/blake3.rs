//! Pure-Rust, zero-`unsafe`, zero-panic canonical BLAKE3 implementation for Fret ABI v1 hashes.
//!
//! Implements the BLAKE3 specification for standard hashing, little-endian `BLAKE3_64`,
//! `BLAKE3_128`, and domain-separated `BLAKE3_128(domain || prefix || body)` digests used
//! by `.fretb` and `.fretpak` containers (`docs/fret-pkg-abi-spec.md` §2–§3).
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

/// Domain separator for `Mod` `binding_hash` (`TargetPkgIdHash`).
pub const DOMAIN_PKGID: &[u8; 16] = b"fretb-v1-pkgid\0\0";

const OUT_LEN: usize = 32;
const BLOCK_LEN: usize = 64;
const CHUNK_LEN: usize = 1024;

const CHUNK_START: u32 = 1 << 0;
const CHUNK_END: u32 = 1 << 1;
const PARENT: u32 = 1 << 2;
const ROOT: u32 = 1 << 3;

const IV: [u32; 8] = [
    0x6A09_E667,
    0xBB67_AE85,
    0x3C6E_F372,
    0xA54F_F53A,
    0x510E_527F,
    0x9B05_688C,
    0x1F83_D9AB,
    0x5BE0_CD19,
];

const MSG_PERMUTATION: [usize; 16] = [2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8];

#[inline]
fn g(state: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize, mx: u32, my: u32) {
    let (Some(&sa), Some(&sb), Some(&sc), Some(&sd)) =
        (state.get(a), state.get(b), state.get(c), state.get(d))
    else {
        return;
    };
    let mut va = sa.wrapping_add(sb).wrapping_add(mx);
    let mut vd = (sd ^ va).rotate_right(16);
    let mut vc = sc.wrapping_add(vd);
    let mut vb = (sb ^ vc).rotate_right(12);
    va = va.wrapping_add(vb).wrapping_add(my);
    vd = (vd ^ va).rotate_right(8);
    vc = vc.wrapping_add(vd);
    vb = (vb ^ vc).rotate_right(7);
    if let Some(slot) = state.get_mut(a) {
        *slot = va;
    }
    if let Some(slot) = state.get_mut(b) {
        *slot = vb;
    }
    if let Some(slot) = state.get_mut(c) {
        *slot = vc;
    }
    if let Some(slot) = state.get_mut(d) {
        *slot = vd;
    }
}

#[inline]
fn round(state: &mut [u32; 16], m: &[u32; 16]) {
    g(state, 0, 4, 8, 12, m[0], m[1]);
    g(state, 1, 5, 9, 13, m[2], m[3]);
    g(state, 2, 6, 10, 14, m[4], m[5]);
    g(state, 3, 7, 11, 15, m[6], m[7]);
    g(state, 0, 5, 10, 15, m[8], m[9]);
    g(state, 1, 6, 11, 12, m[10], m[11]);
    g(state, 2, 7, 8, 13, m[12], m[13]);
    g(state, 3, 4, 9, 14, m[14], m[15]);
}

#[inline]
fn permute(m: &mut [u32; 16]) {
    let mut permuted = [0u32; 16];
    for (dst, &src_idx) in permuted.iter_mut().zip(MSG_PERMUTATION.iter()) {
        if let Some(&val) = m.get(src_idx) {
            *dst = val;
        }
    }
    *m = permuted;
}

fn compress(
    chaining_value: &[u32; 8],
    block_words: &[u32; 16],
    counter: u64,
    block_len: u32,
    flags: u32,
) -> [u32; 16] {
    let mut state = [
        chaining_value[0],
        chaining_value[1],
        chaining_value[2],
        chaining_value[3],
        chaining_value[4],
        chaining_value[5],
        chaining_value[6],
        chaining_value[7],
        IV[0],
        IV[1],
        IV[2],
        IV[3],
        counter as u32,
        (counter >> 32) as u32,
        block_len,
        flags,
    ];
    let mut block = *block_words;
    round(&mut state, &block);
    permute(&mut block);
    round(&mut state, &block);
    permute(&mut block);
    round(&mut state, &block);
    permute(&mut block);
    round(&mut state, &block);
    permute(&mut block);
    round(&mut state, &block);
    permute(&mut block);
    round(&mut state, &block);
    permute(&mut block);
    round(&mut state, &block);

    for i in 0..8 {
        if let (Some(&lo), Some(&hi), Some(&cv)) =
            (state.get(i), state.get(i + 8), chaining_value.get(i))
        {
            if let Some(slot) = state.get_mut(i) {
                *slot = lo ^ hi;
            }
            if let Some(slot) = state.get_mut(i + 8) {
                *slot = hi ^ cv;
            }
        }
    }
    state
}

#[inline]
fn first_8_words(output: [u32; 16]) -> [u32; 8] {
    [
        output[0], output[1], output[2], output[3], output[4], output[5], output[6], output[7],
    ]
}

fn words_from_little_endian_bytes(bytes: &[u8; BLOCK_LEN]) -> [u32; 16] {
    let mut out = [0u32; 16];
    for (slot, chunk) in out.iter_mut().zip(bytes.as_chunks::<4>().0.iter()) {
        *slot = u32::from_le_bytes(*chunk);
    }
    out
}

#[derive(Clone, Copy)]
struct Output {
    input_chaining_value: [u32; 8],
    block_words: [u32; 16],
    counter: u64,
    block_len: u32,
    flags: u32,
}

impl Output {
    fn chaining_value(&self) -> [u32; 8] {
        first_8_words(compress(
            &self.input_chaining_value,
            &self.block_words,
            self.counter,
            self.block_len,
            self.flags,
        ))
    }

    fn root_hash_32(&self) -> [u8; OUT_LEN] {
        let words = compress(
            &self.input_chaining_value,
            &self.block_words,
            0,
            self.block_len,
            self.flags | ROOT,
        );
        let mut out = [0u8; OUT_LEN];
        for (dst, &w) in out
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(words.iter().take(8))
        {
            *dst = w.to_le_bytes();
        }
        out
    }
}

#[derive(Clone)]
struct ChunkState {
    chaining_value: [u32; 8],
    chunk_counter: u64,
    block: [u8; BLOCK_LEN],
    block_len: u8,
    blocks_compressed: u8,
    flags: u32,
}

impl ChunkState {
    fn new(key_words: [u32; 8], chunk_counter: u64, flags: u32) -> Self {
        Self {
            chaining_value: key_words,
            chunk_counter,
            block: [0; BLOCK_LEN],
            block_len: 0,
            blocks_compressed: 0,
            flags,
        }
    }

    fn len(&self) -> usize {
        BLOCK_LEN * usize::from(self.blocks_compressed) + usize::from(self.block_len)
    }

    fn start_flag(&self) -> u32 {
        if self.blocks_compressed == 0 {
            CHUNK_START
        } else {
            0
        }
    }

    fn update(&mut self, mut input: &[u8]) {
        while !input.is_empty() {
            if usize::from(self.block_len) == BLOCK_LEN {
                let block_words = words_from_little_endian_bytes(&self.block);
                self.chaining_value = first_8_words(compress(
                    &self.chaining_value,
                    &block_words,
                    self.chunk_counter,
                    BLOCK_LEN as u32,
                    self.flags | self.start_flag(),
                ));
                self.blocks_compressed = self.blocks_compressed.saturating_add(1);
                self.block = [0; BLOCK_LEN];
                self.block_len = 0;
            }
            let cur_len = usize::from(self.block_len);
            let take = (BLOCK_LEN.saturating_sub(cur_len)).min(input.len());
            if let (Some(dst), Some(src)) = (
                self.block.get_mut(cur_len..cur_len + take),
                input.get(..take),
            ) {
                dst.copy_from_slice(src);
            }
            self.block_len = (cur_len + take) as u8;
            input = input.get(take..).unwrap_or(&[]);
        }
    }

    fn output(&self) -> Output {
        Output {
            input_chaining_value: self.chaining_value,
            block_words: words_from_little_endian_bytes(&self.block),
            counter: self.chunk_counter,
            block_len: u32::from(self.block_len),
            flags: self.flags | self.start_flag() | CHUNK_END,
        }
    }
}

fn parent_output(
    left_child_cv: [u32; 8],
    right_child_cv: [u32; 8],
    key_words: [u32; 8],
    flags: u32,
) -> Output {
    let mut block_words = [0u32; 16];
    for (dst, &w) in block_words.iter_mut().take(8).zip(left_child_cv.iter()) {
        *dst = w;
    }
    for (dst, &w) in block_words.iter_mut().skip(8).zip(right_child_cv.iter()) {
        *dst = w;
    }
    Output {
        input_chaining_value: key_words,
        block_words,
        counter: 0,
        block_len: BLOCK_LEN as u32,
        flags: PARENT | flags,
    }
}

fn parent_cv(
    left_child_cv: [u32; 8],
    right_child_cv: [u32; 8],
    key_words: [u32; 8],
    flags: u32,
) -> [u32; 8] {
    parent_output(left_child_cv, right_child_cv, key_words, flags).chaining_value()
}

/// Incremental pure-Rust BLAKE3 hasher.
#[derive(Clone)]
pub struct Blake3Hasher {
    chunk_state: ChunkState,
    key_words: [u32; 8],
    cv_stack: [[u32; 8]; 54],
    cv_stack_len: u8,
    flags: u32,
}

impl core::fmt::Debug for Blake3Hasher {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Blake3Hasher")
            .field("chunks_started", &self.chunk_state.chunk_counter)
            .field("cv_stack_len", &self.cv_stack_len)
            .finish()
    }
}

impl Default for Blake3Hasher {
    fn default() -> Self {
        Self::new()
    }
}

impl Blake3Hasher {
    /// Creates a new standard BLAKE3 hasher.
    pub fn new() -> Self {
        Self {
            chunk_state: ChunkState::new(IV, 0, 0),
            key_words: IV,
            cv_stack: [[0; 8]; 54],
            cv_stack_len: 0,
            flags: 0,
        }
    }

    fn push_stack(&mut self, cv: [u32; 8]) {
        if let Some(slot) = self.cv_stack.get_mut(usize::from(self.cv_stack_len)) {
            *slot = cv;
            self.cv_stack_len = self.cv_stack_len.saturating_add(1);
        }
    }

    fn pop_stack(&mut self) -> [u32; 8] {
        self.cv_stack_len = self.cv_stack_len.saturating_sub(1);
        self.cv_stack
            .get(usize::from(self.cv_stack_len))
            .copied()
            .unwrap_or([0; 8])
    }

    fn add_chunk_chaining_value(&mut self, mut new_cv: [u32; 8], mut total_chunks: u64) {
        while total_chunks & 1 == 0 {
            new_cv = parent_cv(self.pop_stack(), new_cv, self.key_words, self.flags);
            total_chunks >>= 1;
        }
        self.push_stack(new_cv);
    }

    /// Feeds input bytes into the hasher.
    pub fn update(&mut self, mut input: &[u8]) {
        while !input.is_empty() {
            if self.chunk_state.len() == CHUNK_LEN {
                let chunk_cv = self.chunk_state.output().chaining_value();
                let total_chunks = self.chunk_state.chunk_counter.saturating_add(1);
                self.add_chunk_chaining_value(chunk_cv, total_chunks);
                self.chunk_state = ChunkState::new(self.key_words, total_chunks, self.flags);
            }
            let want = CHUNK_LEN.saturating_sub(self.chunk_state.len());
            let take = want.min(input.len());
            if let Some(slice) = input.get(..take) {
                self.chunk_state.update(slice);
            }
            input = input.get(take..).unwrap_or(&[]);
        }
    }

    /// Finalizes and returns the canonical 32-byte BLAKE3 digest.
    pub fn finalize(&self) -> [u8; OUT_LEN] {
        let mut output = self.chunk_state.output();
        let mut parent_nodes_remaining = usize::from(self.cv_stack_len);
        while parent_nodes_remaining > 0 {
            parent_nodes_remaining -= 1;
            let left = self
                .cv_stack
                .get(parent_nodes_remaining)
                .copied()
                .unwrap_or([0; 8]);
            output = parent_output(left, output.chaining_value(), self.key_words, self.flags);
        }
        output.root_hash_32()
    }
}

/// Computes the full 32-byte canonical BLAKE3 digest.
pub fn blake3_hash(input: &[u8]) -> [u8; 32] {
    let mut h = Blake3Hasher::new();
    h.update(input);
    h.finalize()
}

/// Computes canonical little-endian `BLAKE3_64(msg) = u64::from_le_bytes(blake3(msg)[0..8])`.
pub fn blake3_64(input: &[u8]) -> u64 {
    let digest = blake3_hash(input);
    u64::from_le_bytes([
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
    ])
}

/// Computes canonical `BLAKE3_128(msg) = blake3(msg)[0..16]`.
pub fn blake3_128(input: &[u8]) -> [u8; 16] {
    let digest = blake3_hash(input);
    [
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
        digest[8], digest[9], digest[10], digest[11], digest[12], digest[13], digest[14],
        digest[15],
    ]
}

/// Computes domain-separated `BLAKE3_128(domain || prefix || body)` matching `fret-loader` closures.
pub fn blake3_128_domain(domain: &[u8; 16], prefix: &[u8], body: &[u8]) -> [u8; 16] {
    let mut h = Blake3Hasher::new();
    h.update(domain);
    h.update(prefix);
    h.update(body);
    let digest = h.finalize();
    [
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
        digest[8], digest[9], digest[10], digest[11], digest[12], digest[13], digest[14],
        digest[15],
    ]
}
