//! UTF-16 text, the way Windows wants it.

use alloc::vec;
use alloc::vec::Vec;
use core::ops::Deref;

use windows_sys::core::PCWSTR;
use windows_sys::w;

/// Characters that end with a zero, or nothing at all.
#[derive(Default)]
pub struct Text(Vec<u16>);

/// Puts texts in the places of the `~` in a template.
macro_rules! text {
    ($template:expr $(, $part:expr)*) => {
        $crate::text::join($template, &[$(&$part[..]),*])
    };
}

#[inline(never)]
pub fn join(template: &str, parts: &[&[u16]]) -> Text {
    let mut parts = parts.iter();
    let mut text = Vec::with_capacity(template.len() + 64);
    for character in template.chars() {
        match character {
            '~' => text.extend_from_slice(parts.next().copied().unwrap_or_default()),
            // None of the templates has a character that takes more than one.
            _ => text.push(character as u16),
        }
    }
    text.push(0);
    Text(text)
}

impl Text {
    pub const EMPTY: Text = Text(Vec::new());

    /// Room for a Windows function to write to. `fill` returns how much it wrote.
    #[inline(never)]
    pub fn from_call(size: usize, fill: &dyn Fn(*mut u16, u32) -> u32) -> Self {
        let mut text = vec![0; size + 1];
        let length = fill(text.as_mut_ptr(), size as u32) as usize;
        text.truncate(length.min(size));
        text.push(0);
        Text(text)
    }

    /// For functions that take a zero at the end instead of a length.
    pub fn z(&self) -> PCWSTR {
        if self.0.is_empty() {
            w!("")
        } else {
            self.0.as_ptr()
        }
    }

    pub fn push(&mut self, character: u16) {
        self.0.pop();
        self.0.extend_from_slice(&[character, 0]);
    }

    /// Removes the last character, both halves of it if it has two.
    pub fn pop(&mut self) {
        let low = |unit: Option<&u16>| unit.is_some_and(|unit| (0xDC00..0xE000).contains(unit));
        let count = if low(self.last()) { 2 } else { 1 };
        self.0.truncate(self.len().saturating_sub(count));
        self.0.push(0);
    }
}

impl Deref for Text {
    type Target = [u16];
    fn deref(&self) -> &[u16] {
        self.0.split_last().map_or(&[], |(_, text)| text)
    }
}

/// The text up to its terminating zero.
pub unsafe fn from_ptr<'a>(text: PCWSTR) -> &'a [u16] {
    let mut length = 0;
    while *text.add(length) != 0 {
        length += 1;
    }
    core::slice::from_raw_parts(text, length)
}

/// Whether it is this ASCII text, in lower or upper case.
#[inline(never)]
pub fn is(text: &[u16], ascii: &str) -> bool {
    text.len() == ascii.len()
        && text.iter().zip(ascii.bytes()).all(|(&a, b)| {
            let lower = |unit: u16| {
                if (65..91).contains(&unit) {
                    unit | 32
                } else {
                    unit
                }
            };
            lower(a) == lower(b as u16)
        })
}

/// Copies as much as fits, with a zero at the end.
pub fn copy_to(text: &[u16], to: &mut [u16]) {
    let length = text.len().min(to.len() - 1);
    to[..length].copy_from_slice(&text[..length]);
    to[length] = 0;
}

/// A number with at least this many digits.
#[inline(never)]
pub fn digits(number: u32, base: u32, least: usize) -> Text {
    let mut text = vec![0];
    let mut rest = number;
    while rest > 0 || text.len() <= least {
        let digit = (rest % base) as u16;
        text.push(if digit < 10 { 48 + digit } else { 55 + digit });
        rest /= base;
    }
    text.reverse();
    Text(text)
}

pub fn number(number: i32) -> Text {
    let digits = digits(number.unsigned_abs(), 10, 1);
    if number < 0 {
        text!("-~", digits)
    } else {
        digits
    }
}

/// A colour the way it is written on the web.
pub fn hex(color: u32) -> Text {
    text!("#~", digits(color & 0xFF_FFFF, 16, 6))
}

/// What comes after the last occurrence of a character, or everything.
pub fn split_last(text: &[u16], at: u16) -> &[u16] {
    text.rsplit(|&unit| unit == at).next().unwrap_or_default()
}
