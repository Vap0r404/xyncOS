//! Random values from the kernel.

use std::fs::File;
use std::io::Read;

use anyhow::{Context, Result};

fn bytes<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .context("cannot read /dev/urandom")?;
    Ok(bytes)
}

/// A salt for SHA-512 crypt, 96 bits.
pub fn salt() -> Result<String> {
    const LETTERS: &[u8; 64] = b"./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    Ok(bytes::<16>()?.iter().map(|byte| char::from(LETTERS[usize::from(byte % 64)])).collect())
}

/// A code of eight digits: MokManager always uses the US keyboard layout, where these
/// are in the same place as on most others.
pub fn code() -> Result<String> {
    Ok(format!("{:08}", u64::from_le_bytes(bytes()?) % 100_000_000))
}

/// A version 4 UUID.
pub fn uuid() -> Result<String> {
    let mut b = bytes::<16>()?;
    b[6] = b[6] & 0x0f | 0x40;
    b[8] = b[8] & 0x3f | 0x80;
    let hex: String = b.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]))
}
