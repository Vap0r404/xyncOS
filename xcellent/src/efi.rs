//! Firmware variables: the boot entry, and the request to approve a key.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use sha_crypt::{Sha512Params, sha512_crypt};

use crate::random;
use crate::system::System;

const VARIABLES: &str = "/sys/firmware/efi/efivars";
/// The UEFI specification's own variables, such as BootOrder.
const GLOBAL: &str = "8be4df61-93ca-11d2-aa0d-00e098032b8c";
/// shim's variables.
const SHIM: &str = "605dab50-e046-4300-abb6-3dd810dd8b23";
/// Signature type: an X.509 certificate.
const X509: &str = "a5c059a1-94e4-4aa7-87b5-ab155c2bf072";
/// Kept without power, and visible to the boot loader and the running system.
const ATTRIBUTES: u32 = 7;
const LABEL: &str = "xyncOS";
const LOADER: &str = r"\EFI\xyncOS\shimx64.efi";
/// 5000 is the default of SHA-512 crypt, and MokManager needs a moment for it.
const ROUNDS: u32 = 5000;

/// The EFI system partition, as a boot entry describes it.
pub struct Partition {
    pub number: u32,
    /// In sectors of the disk.
    pub start: u64,
    pub size: u64,
    pub uuid: String,
}

/// The bytes of a GUID. Its first three fields are little-endian.
fn guid(text: &str) -> Result<[u8; 16]> {
    let hex = text.replace('-', "");
    let value = u128::from_str_radix(&hex, 16)
        .ok()
        .filter(|_| hex.len() == 32)
        .with_context(|| format!("not a UUID: {text}"))?;
    let mut bytes = value.to_be_bytes();
    bytes[..4].reverse();
    bytes[4..6].reverse();
    bytes[6..8].reverse();
    Ok(bytes)
}

fn utf16(text: &str) -> Vec<u8> {
    text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}

/// An EFI_LOAD_OPTION that starts shim from the partition.
fn load_option(partition: &Partition) -> Result<Vec<u8>> {
    // A hard drive node: type 4, subtype 1, 42 bytes.
    let mut path = vec![4, 1, 42, 0];
    path.extend(partition.number.to_le_bytes());
    path.extend(partition.start.to_le_bytes());
    path.extend(partition.size.to_le_bytes());
    path.extend(guid(&partition.uuid)?);
    // The disk has a GPT, and the signature is the partition's GUID.
    path.extend([2, 2]);
    // A file path node: type 4, subtype 4.
    let file = utf16(LOADER);
    path.extend([4, 4]);
    path.extend((file.len() as u16 + 4).to_le_bytes());
    path.extend(file);
    // The end of the path.
    path.extend([0x7f, 0xff, 4, 0]);

    let mut option = 1u32.to_le_bytes().to_vec(); // active
    option.extend((path.len() as u16).to_le_bytes());
    option.extend(utf16(LABEL));
    option.extend(path);
    Ok(option)
}

/// Put an entry first, and keep the order of the others.
fn first_in_order(order: &[u8], entry: u16) -> Vec<u8> {
    let entry = entry.to_le_bytes();
    let others = order.as_chunks::<2>().0.iter().filter(|other| **other != entry).flatten();
    entry.iter().chain(others).copied().collect()
}

/// An EFI_SIGNATURE_LIST with one certificate, as in MokNew.
fn signature_list(certificate: &[u8]) -> Result<Vec<u8>> {
    let entry_size = certificate.len() as u32 + 16;
    let mut list = guid(X509)?.to_vec();
    list.extend((entry_size + 28).to_le_bytes());
    list.extend(0u32.to_le_bytes());
    list.extend(entry_size.to_le_bytes());
    list.extend(guid(SHIM)?);
    list.extend(certificate);
    Ok(list)
}

/// shim's PASSWORD_CRYPT, which MokManager checks the typed code against.
fn password_crypt(code: &str, salt: &str) -> Result<Vec<u8>> {
    let parameters = Sha512Params::new(ROUNDS as usize)
        .map_err(|error| anyhow::anyhow!("invalid hash parameters: {error:?}"))?;
    let hash = sha512_crypt(code.as_bytes(), salt.as_bytes(), &parameters)
        .map_err(|error| anyhow::anyhow!("cannot hash the code: {error:?}"))?;
    let mut data = 4u16.to_le_bytes().to_vec(); // SHA512_BASED
    data.extend(u64::from(ROUNDS).to_le_bytes());
    data.extend((salt.len() as u16).to_le_bytes());
    data.extend(salt.as_bytes());
    data.resize(12 + 32, 0);
    data.extend(hash);
    data.resize(12 + 32 + 128, 0);
    Ok(data)
}

fn path(name: &str, vendor: &str) -> PathBuf {
    PathBuf::from(format!("{VARIABLES}/{name}-{vendor}"))
}

/// Read a variable without its attributes. A missing one is empty.
fn read(name: &str, vendor: &str) -> Vec<u8> {
    fs::read(path(name, vendor))
        .ok()
        .and_then(|data| data.get(4..).map(<[u8]>::to_vec))
        .unwrap_or_default()
}

fn write(system: &System, name: &str, vendor: &str, data: &[u8]) -> Result<()> {
    let path = path(name, vendor);
    if system.dry_run {
        println!("+ write {} ({} bytes)", path.display(), data.len());
        return Ok(());
    }
    if path.exists() {
        // Linux protects variables that it does not know from being changed by accident.
        system.run("chattr", &["-i", path.to_str().context("path is not UTF-8")?])?;
    }
    let mut value = ATTRIBUTES.to_le_bytes().to_vec();
    value.extend(data);
    // The kernel needs all of it in one write, and must not see an empty file first.
    let written = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .and_then(|mut file| file.write(&value))
        .with_context(|| format!("the firmware did not accept the variable {name}"))?;
    ensure!(written == value.len(), "the firmware variable {name} was not written completely");
    Ok(())
}

/// Make the firmware start xyncOS first. Other systems keep their entries.
pub fn add_boot_entry(system: &System, partition: &Partition) -> Result<()> {
    let option = load_option(partition)?;
    let mut free = None;
    let mut number = None;
    for candidate in 0..=0xffff_u16 {
        let data = read(&format!("Boot{candidate:04X}"), GLOBAL);
        if data == option {
            number = Some(candidate);
            break;
        }
        if data.is_empty() && free.is_none() {
            free = Some(candidate);
        }
        // Firmware numbers its entries from the start, so do not try all of them.
        if candidate > 0x1ff && free.is_some() {
            break;
        }
    }
    let number = match (number, free) {
        (Some(number), _) => number,
        (None, Some(free)) => {
            write(system, &format!("Boot{free:04X}"), GLOBAL, &option)?;
            free
        }
        (None, None) => anyhow::bail!("the firmware has no room for a boot entry"),
    };
    let order = first_in_order(&read("BootOrder", GLOBAL), number);
    write(system, "BootOrder", GLOBAL, &order)
}

/// Ask shim to open MokManager at the next start, which adds the certificate to the
/// trusted ones after someone types the code.
pub fn request_approval(system: &System, certificate: &[u8], code: &str) -> Result<()> {
    write(system, "MokAuth", SHIM, &password_crypt(code, &random::salt()?)?)?;
    write(system, "MokNew", SHIM, &signature_list(certificate)?)
}

/// Whether the firmware enforces Secure Boot right now.
pub fn secure_boot_is_on() -> bool {
    read("SecureBoot", GLOBAL) == [1]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_guids() {
        let esp = guid("c12a7328-f81f-11d2-ba4b-00a0c93ec93b").unwrap();
        assert_eq!(esp[..8], [0x28, 0x73, 0x2a, 0xc1, 0x1f, 0xf8, 0xd2, 0x11]);
        assert_eq!(esp[8..], [0xba, 0x4b, 0x00, 0xa0, 0xc9, 0x3e, 0xc9, 0x3b]);
        assert!(guid("1234-ABCD").is_err());
    }

    #[test]
    fn builds_a_boot_entry() {
        let uuid = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b".to_owned();
        let option =
            load_option(&Partition { number: 1, start: 2048, size: 1 << 20, uuid }).unwrap();
        assert_eq!(option[..4], [1, 0, 0, 0]);
        let path = usize::from(u16::from_le_bytes([option[4], option[5]]));
        // The label is "xyncOS" and a zero, in UTF-16.
        assert_eq!(option.len(), 6 + 14 + path);
        assert_eq!(option[20..24], [4, 1, 42, 0]);
        assert_eq!(option[20 + 42..20 + 44], [4, 4]);
        assert!(option.ends_with(&[0x7f, 0xff, 4, 0]));
    }

    #[test]
    fn keeps_the_order_of_other_systems() {
        assert_eq!(first_in_order(&[], 3), [3, 0]);
        assert_eq!(first_in_order(&[1, 0, 3, 0, 2, 0], 3), [3, 0, 1, 0, 2, 0]);
    }

    #[test]
    fn builds_the_approval_request() {
        let list = signature_list(b"certificate").unwrap();
        assert_eq!(list.len(), 28 + 16 + 11);
        assert_eq!(list[16..20], 55u32.to_le_bytes());
        assert_eq!(list[24..28], 27u32.to_le_bytes());

        // The size that shim checks.
        let data = password_crypt("Hello world!", "saltstring").unwrap();
        assert_eq!(data.len(), 172);
        assert_eq!(data[..12], [4, 0, 0x88, 0x13, 0, 0, 0, 0, 0, 0, 10, 0]);
        assert_eq!(&data[12..22], b"saltstring");
        assert!(data[22..44].iter().chain(&data[108..]).all(|byte| *byte == 0));
    }
}
