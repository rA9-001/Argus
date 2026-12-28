//! Writes PNG files, on several cores.
//!
//! The image is cut into strips of rows. Every strip is filtered and compressed on its own, with
//! the end of the strip above as its dictionary, and becomes one `IDAT` chunk. Each compressed
//! strip ends on a byte boundary, so together they are a single valid stream.

use alloc::vec;
use alloc::vec::Vec;
use core::arch::x86_64::*;
use core::iter::repeat_n;

use crate::threads::{Slots, parallel};

/// Filtered bytes in one strip: enough to compress well, small enough to share out evenly.
const STRIP: usize = 192 * 1024;
/// How far back a match can reach.
const WINDOW: usize = 32 * 1024;

/// Encodes opaque `0x??RRGGBB` pixels, from the top row to the bottom one.
pub fn encode(pixels: &[u32], width: usize) -> Vec<u8> {
    let height = pixels.len() / width;
    let row = width * 3 + 1;
    let rows = STRIP.div_ceil(row);
    let strips = Slots::new(height.div_ceil(rows));
    let crc = crc_table();

    parallel(strips.len(), &|index| {
        let top = index * rows;
        let bottom = (top + rows).min(height);
        // The rows above are only here for matches to point at.
        let above = WINDOW.div_ceil(row).min(top);
        let data = filter(pixels, width, top - above, bottom);
        let start = above * row;

        let mut chunk = Vec::with_capacity(data.len() / 8);
        chunk.extend_from_slice(b"\0\0\0\0IDAT");
        if index == 0 {
            chunk.extend_from_slice(&[0x78, 0x9C]);
        }
        let mut bits = Bits::new(chunk);
        deflate(&data, start, &mut bits);
        bits.put(0, 3); // An empty stored block: it fills up the last byte.
        bits.align();
        bits.out.extend_from_slice(&[0, 0, 0xFF, 0xFF]);
        let mut chunk = bits.out;
        seal(&mut chunk, &crc);
        let data = &data[start..];
        strips.set(index, (chunk, adler(data), data.len()));
    });

    let mut png = Vec::with_capacity(64 * 1024);
    png.extend_from_slice(b"\x89PNG\r\n\x1A\n");
    let chunk = |name: &[u8; 4], parts: &[&[u8]]| {
        let mut chunk = vec![0; 4];
        chunk.extend_from_slice(name);
        parts.iter().for_each(|part| chunk.extend_from_slice(part));
        seal(&mut chunk, &crc);
        chunk
    };
    let size = [(width as u32).to_be_bytes(), (height as u32).to_be_bytes()];
    // 8 bits per channel, red, green and blue.
    png.append(&mut chunk(b"IHDR", &[&size[0], &size[1], &[8, 2, 0, 0, 0]]));
    png.append(&mut chunk(b"sRGB", &[&[0]]));
    // 96 dots per inch, given per metre.
    let density = 3780u32.to_be_bytes();
    png.append(&mut chunk(b"pHYs", &[&density, &density, &[1]]));

    let (mut a, mut b) = (1, 0);
    for (mut strip, (a2, b2), length) in strips.into_iter() {
        png.append(&mut strip);
        b = (b + b2 + (length as u64 % ADLER) * (a + ADLER - 1)) % ADLER;
        a = (a + a2 + ADLER - 1) % ADLER;
    }
    // An empty last block, and the checksum of everything.
    let sum = ((b << 16 | a) as u32).to_be_bytes();
    png.append(&mut chunk(b"IDAT", &[&[3, 0], &sum]));
    png.append(&mut chunk(b"IEND", &[]));
    png
}

/// Fills in the length of a chunk and adds its checksum.
fn seal(chunk: &mut Vec<u8>, table: &[u32; 256]) {
    let length = (chunk.len() - 8) as u32;
    chunk[..4].copy_from_slice(&length.to_be_bytes());
    let crc = chunk[4..].iter().fold(!0, |crc: u32, &byte| {
        crc >> 8 ^ table[(crc as u8 ^ byte) as usize]
    });
    chunk.extend_from_slice(&(!crc).to_be_bytes());
}

fn crc_table() -> [u32; 256] {
    core::array::from_fn(|index| {
        (0..8).fold(index as u32, |crc, _| {
            crc >> 1 ^ if crc & 1 != 0 { 0xEDB8_8320 } else { 0 }
        })
    })
}

const ADLER: u64 = 65521;

fn adler(data: &[u8]) -> (u64, u64) {
    data.chunks(4096).fold((1, 0), |(mut a, mut b), part| {
        for &byte in part {
            a += byte as u64;
            b += a;
        }
        (a % ADLER, b % ADLER)
    })
}

// ------------------------------------------------------------------------------------- Filters

/// Turns rows of pixels into bytes that compress well: the differences to their neighbours.
fn filter(pixels: &[u32], width: usize, top: usize, bottom: usize) -> Vec<u8> {
    // One black pixel in front, and room behind to read and write 16 bytes at a time.
    let size = 3 + width * 3 + 16;
    let mut above = vec![0u8; size];
    let mut current = vec![0u8; size];
    let mut tries: [Vec<u8>; 4] = core::array::from_fn(|_| vec![0u8; size]);
    let mut out = Vec::with_capacity((width * 3 + 1) * (bottom - top));

    let unpack = |row: usize, to: &mut [u8]| {
        let row = &pixels[row * width..][..width];
        for (pixel, to) in row.iter().zip(to[3..].as_chunks_mut::<3>().0) {
            let [blue, green, red, _] = pixel.to_le_bytes();
            *to = [red, green, blue];
        }
    };
    if top > 0 {
        unpack(top - 1, &mut above);
    }
    for row in top..bottom {
        unpack(row, &mut current);
        let best = if current == above {
            // The usual case on a screen.
            tries[UP].fill(0);
            UP
        } else {
            unsafe { try_all(&current, &above, width * 3, &mut tries) }
        };
        out.push([0, 1, 2, 4][best]);
        out.extend_from_slice(&tries[best][..width * 3]);
        core::mem::swap(&mut above, &mut current);
    }
    out
}

const UP: usize = 2;

/// Applies the filters None, Sub, Up and Paeth. Returns the one with the smallest differences.
unsafe fn try_all(row: &[u8], above: &[u8], length: usize, to: &mut [Vec<u8>; 4]) -> usize {
    let zero = _mm_setzero_si128();
    let mut sums = [zero; 4];
    let read = |from: &[u8], at: usize| unsafe { _mm_loadu_si128(from.as_ptr().add(at).cast()) };

    for at in (0..length).step_by(16) {
        let x = read(row, at + 3);
        let a = read(row, at);
        let b = read(above, at + 3);
        let c = read(above, at);

        // Whichever of left, above and above left is the closest to left + above - above left.
        let near = |half: unsafe fn(__m128i, __m128i) -> __m128i| unsafe {
            let (a, b, c) = (half(a, zero), half(b, zero), half(c, zero));
            let size = |v| _mm_max_epi16(v, _mm_sub_epi16(zero, v));
            let (up, left) = (_mm_sub_epi16(b, c), _mm_sub_epi16(a, c));
            let (pa, pb, pc) = (size(up), size(left), size(_mm_add_epi16(up, left)));
            let least = _mm_min_epi16(pa, _mm_min_epi16(pb, pc));
            let pick =
                |mask, yes, no| _mm_or_si128(_mm_and_si128(mask, yes), _mm_andnot_si128(mask, no));
            let or_c = pick(_mm_cmpeq_epi16(least, pb), b, c);
            pick(_mm_cmpeq_epi16(least, pa), a, or_c)
        };
        let paeth = _mm_packus_epi16(near(low), near(high));

        for (index, guess) in [zero, a, b, paeth].into_iter().enumerate() {
            let rest = _mm_sub_epi8(x, guess);
            _mm_storeu_si128(to[index].as_mut_ptr().add(at).cast(), rest);
            let size = _mm_min_epu8(rest, _mm_sub_epi8(zero, rest));
            sums[index] = _mm_add_epi64(sums[index], _mm_sad_epu8(size, zero));
        }
    }
    let total = |sum| _mm_cvtsi128_si64(_mm_add_epi64(sum, _mm_unpackhi_epi64(sum, sum)));
    (0..4).min_by_key(|&index| total(sums[index])).unwrap_or(0)
}

unsafe fn low(a: __m128i, b: __m128i) -> __m128i {
    _mm_unpacklo_epi8(a, b)
}

unsafe fn high(a: __m128i, b: __m128i) -> __m128i {
    _mm_unpackhi_epi8(a, b)
}

// ------------------------------------------------------------------------------------- Deflate

struct Bits {
    out: Vec<u8>,
    waiting: u64,
    count: u32,
}

impl Bits {
    fn new(out: Vec<u8>) -> Self {
        Bits {
            out,
            waiting: 0,
            count: 0,
        }
    }

    /// Up to 32 bits at a time.
    fn put(&mut self, value: u32, count: u32) {
        self.waiting |= (value as u64) << self.count;
        self.count += count;
        if self.count >= 32 {
            self.out
                .extend_from_slice(&(self.waiting as u32).to_le_bytes());
            self.waiting >>= 32;
            self.count -= 32;
        }
    }

    fn align(&mut self) {
        let bytes = self.count.div_ceil(8) as usize;
        self.out
            .extend_from_slice(&self.waiting.to_le_bytes()[..bytes]);
        (self.waiting, self.count) = (0, 0);
    }
}

const HASH_BITS: u32 = 15;
/// How many earlier places are compared before the best one so far is taken.
const CHAIN: usize = 24;
/// Good enough not to look any further.
const GOOD: usize = 64;
const SHORTEST: usize = 4;
const LONGEST: usize = 258;
/// Literals and matches in one block, which has codes of its own.
const BLOCK: usize = 24 * 1024;
const END: usize = 256;

/// Finds repetitions through chains of places that start with the same four bytes.
struct Matcher<'a> {
    data: &'a [u8],
    /// The last place of every hash, plus one.
    heads: Vec<u32>,
    /// The place before each place, plus one.
    chain: Vec<u32>,
}

impl Matcher<'_> {
    fn word(&self, at: usize) -> Option<u32> {
        let bytes = self.data.get(at..at + 4)?;
        Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    /// Makes a place known, and returns the last one with the same hash.
    fn insert(&mut self, at: usize) -> u32 {
        let Some(word) = self.word(at) else { return 0 };
        let hash = (word.wrapping_mul(0x9E37_79B1) >> (32 - HASH_BITS)) as usize;
        let before = core::mem::replace(&mut self.heads[hash], at as u32 + 1);
        self.chain[at % WINDOW] = before;
        before
    }

    /// The longest repetition of what comes at `at`, if it is longer than `least`.
    fn longest(&self, at: usize, mut before: u32, least: usize) -> Option<(usize, usize)> {
        let most = LONGEST.min(self.data.len() - at);
        let mut best = least;
        let mut found = None;
        for _ in 0..CHAIN {
            let Some(from) = (before as usize).checked_sub(1) else {
                break;
            };
            if at - from > WINDOW || best >= most {
                break;
            }
            if self.data[from + best] == self.data[at + best] {
                let length = self.common(from, at, most);
                if length > best {
                    best = length;
                    found = Some((length, at - from));
                    if length >= GOOD {
                        break;
                    }
                }
            }
            before = self.chain[from % WINDOW];
        }
        found
    }

    /// How many bytes are the same at two places.
    fn common(&self, a: usize, b: usize, most: usize) -> usize {
        let (a, b) = (&self.data[a..a + most], &self.data[b..b + most]);
        let mut length = 0;
        while let (Some(x), Some(y)) = (a.get(length..length + 8), b.get(length..length + 8)) {
            let read = |bytes: &[u8]| bytes.try_into().map_or(0, u64::from_le_bytes);
            let different = read(x) ^ read(y);
            if different != 0 {
                return length + different.trailing_zeros() as usize / 8;
            }
            length += 8;
        }
        while length < most && a[length] == b[length] {
            length += 1;
        }
        length
    }
}

/// Compresses `data[start..]`; what is before that can be referred to.
fn deflate(data: &[u8], start: usize, bits: &mut Bits) {
    let mut matcher = Matcher {
        data,
        heads: vec![0; 1 << HASH_BITS],
        chain: vec![0; WINDOW],
    };
    (start.saturating_sub(WINDOW)..start).for_each(|at| _ = matcher.insert(at));

    // Literals are below 256. For matches: the length above bit 16, the distance below.
    let mut tokens = Vec::with_capacity(BLOCK + 1);
    let mut at = start;
    let mut next = None;
    while at < data.len() {
        let mut found = match next.take() {
            Some(found) => found,
            None => {
                let before = matcher.insert(at);
                matcher.longest(at, before, SHORTEST - 1)
            }
        };
        if let Some((length, distance)) = found {
            // A longer match one byte later is worth a literal.
            if length < GOOD && at + 1 < data.len() {
                let before = matcher.insert(at + 1);
                let later = matcher.longest(at + 1, before, length);
                if later.is_some() {
                    next = Some(later);
                    found = None;
                }
            }
            if found.is_some() {
                tokens.push((length as u32) << 16 | (distance as u32 - 1));
                let known = if length < GOOD { at + 2 } else { at + 1 };
                // In a long run, not every place has to be known.
                let step = if length >= GOOD { 5 } else { 1 };
                (known..at + length)
                    .step_by(step)
                    .for_each(|at| _ = matcher.insert(at));
                at += length;
            }
        }
        if found.is_none() {
            tokens.push(data[at] as u32);
            at += 1;
        }
        if tokens.len() >= BLOCK {
            block(&tokens, bits);
            tokens.clear();
        }
    }
    if !tokens.is_empty() {
        block(&tokens, bits);
    }
}

/// The code of a length or distance, with the value and number of the bits that follow it.
/// `steps` is how many codes share the same number of bits, as a power of two.
fn bucket(value: u32, steps: u32) -> (usize, u32, u32) {
    let extra = (value.max(1).ilog2()).saturating_sub(steps);
    let code = (extra << steps) + (value >> extra);
    (code as usize, value & ((1 << extra) - 1), extra)
}

fn length_code(length: u32) -> (usize, u32, u32) {
    if length == LONGEST as u32 {
        return (285, 0, 0);
    }
    let (code, value, extra) = bucket(length - 3, 2);
    (257 + code, value, extra)
}

/// Writes one block with codes made for it.
fn block(tokens: &[u32], bits: &mut Bits) {
    let mut literals = [0u32; 286];
    let mut distances = [0u32; 30];
    literals[END] = 1;
    for &token in tokens {
        if token < 256 {
            literals[token as usize] += 1;
        } else {
            literals[length_code(token >> 16).0] += 1;
            distances[bucket(token & 0xFFFF, 1).0] += 1;
        }
    }
    let literals = Code::new(&literals, 15);
    let distances = Code::new(&distances, 15);

    // The lengths of both codes, with repetitions shortened, and compressed themselves.
    const ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    let used = |code: &Code, least: usize| {
        code.lengths
            .iter()
            .rposition(|&length| length != 0)
            .map_or(least, |last| last + 1)
    };
    let (literal_count, distance_count) = (used(&literals, 257), used(&distances, 1));
    let mut lengths = literals.lengths[..literal_count].to_vec();
    lengths.extend_from_slice(&distances.lengths[..distance_count]);
    let runs = shorten(&lengths);
    let mut counts = [0u32; 19];
    runs.iter().for_each(|run| counts[run.0 as usize] += 1);
    let code = Code::new(&counts, 7);
    let order_count = ORDER
        .iter()
        .rposition(|&at| code.lengths[at] != 0)
        .map_or(4, |at| at + 1);
    let order_count = order_count.max(4);

    bits.put(0b100, 3); // Not the last block, and with its own codes.
    bits.put(literal_count as u32 - 257, 5);
    bits.put(distance_count as u32 - 1, 5);
    bits.put(order_count as u32 - 4, 4);
    for &at in &ORDER[..order_count] {
        bits.put(code.lengths[at] as u32, 3);
    }
    for (symbol, value, extra) in runs {
        code.put(symbol as usize, bits);
        bits.put(value, extra);
    }

    for &token in tokens {
        if token < 256 {
            literals.put(token as usize, bits);
        } else {
            let (symbol, value, extra) = length_code(token >> 16);
            literals.put(symbol, bits);
            bits.put(value, extra);
            let (symbol, value, extra) = bucket(token & 0xFFFF, 1);
            distances.put(symbol, bits);
            bits.put(value, extra);
        }
    }
    literals.put(END, bits);
}

/// Code lengths as symbols: 0 to 15 are themselves, 16 repeats the last one, 17 and 18 are zeros.
fn shorten(lengths: &[u8]) -> Vec<(u8, u32, u32)> {
    let mut runs = Vec::new();
    for run in lengths.chunk_by(|a, b| a == b) {
        let (length, mut count) = (run[0], run.len() as u32);
        if length != 0 {
            runs.push((length, 0, 0));
            count -= 1;
        }
        while count >= 3 {
            let (symbol, least, most, extra) = match (length, count) {
                (0, 11..) => (18, 11, 138, 7),
                (0, _) => (17, 3, 10, 3),
                _ => (16, 3, 6, 2),
            };
            let part = count.min(most);
            runs.push((symbol, part - least, extra));
            count -= part;
        }
        runs.extend(repeat_n((length, 0, 0), count as usize));
    }
    runs
}

/// A Huffman code: how many bits every symbol has, and which.
struct Code {
    lengths: Vec<u8>,
    codes: Vec<u16>,
}

impl Code {
    fn new(counts: &[u32], limit: u8) -> Self {
        let mut counts = counts.to_vec();
        let mut lengths = huffman(&counts);
        while lengths.iter().any(|&length| length > limit) {
            // Rare symbols count for more, until none of them is too long.
            counts
                .iter_mut()
                .for_each(|count| *count = (*count).div_ceil(2));
            lengths = huffman(&counts);
        }

        // Codes of the same length follow each other. They are written from their highest bit.
        let mut codes = vec![0; lengths.len()];
        let mut code = 0u32;
        for length in 1..=limit {
            code <<= 1;
            for (symbol, _) in lengths
                .iter()
                .enumerate()
                .filter(|entry| *entry.1 == length)
            {
                codes[symbol] = (code as u16).reverse_bits() >> (16 - length);
                code += 1;
            }
        }
        Code { lengths, codes }
    }

    fn put(&self, symbol: usize, bits: &mut Bits) {
        bits.put(self.codes[symbol] as u32, self.lengths[symbol] as u32);
    }
}

/// How many bits every symbol should get, by how often it occurs.
fn huffman(counts: &[u32]) -> Vec<u8> {
    let mut lengths = vec![0; counts.len()];
    // Pairs of count and parent; the leaves come first, from rare to frequent.
    let mut symbols: Vec<usize> = (0..counts.len())
        .filter(|&symbol| counts[symbol] > 0)
        .collect();
    symbols.sort_unstable_by_key(|&symbol| counts[symbol]);
    let leaves = symbols.len();
    if leaves < 2 {
        symbols.iter().for_each(|&symbol| lengths[symbol] = 1);
        return lengths;
    }
    let mut nodes: Vec<(u32, usize)> = symbols.iter().map(|&symbol| (counts[symbol], 0)).collect();

    // Joins the two smallest over and over. Joined nodes come out sorted by themselves.
    let (mut leaf, mut joined) = (0, leaves);
    while nodes.len() < leaves * 2 - 1 {
        let parent = nodes.len();
        let mut sum = 0;
        for _ in 0..2 {
            let take_leaf = leaf < leaves && (joined >= parent || nodes[leaf].0 <= nodes[joined].0);
            let at = if take_leaf { &mut leaf } else { &mut joined };
            sum += nodes[*at].0;
            nodes[*at].1 = parent;
            *at += 1;
        }
        nodes.push((sum, 0));
    }

    // From the root down, everything is one bit longer than its parent.
    let mut depths = vec![0u8; nodes.len()];
    for at in (0..nodes.len() - 1).rev() {
        depths[at] = depths[nodes[at].1] + 1;
    }
    symbols
        .iter()
        .zip(depths)
        .for_each(|(&symbol, depth)| lengths[symbol] = depth);
    lengths
}
