//! Ed25519 keys and signatures, which protect the repository index.
//!
//! All of them are text: a prefix that says what it is, and the bytes in hexadecimal.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};

use crate::root::{self, Root};

const KEYS: &str = "etc/xps/keys";
/// The key of the rolling release. The package installs the same file in /etc/xps/keys.
const BUILT_IN: &str = include_str!("../keys/xyncos-rolling.pub");

const PUBLIC: &str = "xps-public:";
const SECRET: &str = "xps-secret:";
const SIGNATURE: &str = "xps-signature:";

/// Print a new pair of keys.
pub fn keygen() -> Result<()> {
    let mut seed = [0; 32];
    getrandom::fill(&mut seed).ok().context("the system has no random numbers")?;
    let key = SigningKey::from_bytes(&seed);
    eprintln!("The public key goes into a .pub file in /{KEYS} on each computer:");
    println!("{}", encode(PUBLIC, key.verifying_key().as_bytes()));
    eprintln!("The secret key signs. Keep it private, and never commit it to a repository:");
    println!("{}", encode(SECRET, &seed));
    Ok(())
}

/// Fail if this file has no secret key.
pub fn check_key(key_file: &Path) -> Result<()> {
    secret_key(None, Some(key_file)).map(drop)
}

fn secret_key(key_env: Option<&str>, key_file: Option<&Path>) -> Result<SigningKey> {
    let (secret, source) = match (key_env, key_file) {
        (Some(name), None) => {
            (std::env::var(name).with_context(|| format!("cannot read ${name}"))?, name.to_owned())
        }
        (None, Some(path)) => (
            fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?,
            path.display().to_string(),
        ),
        _ => bail!("give either --key-env or --key-file"),
    };
    // Never put the text itself in a message.
    let seed = decode(SECRET, &secret).with_context(|| format!("no secret key in {source}"))?;
    Ok(SigningKey::from_bytes(&seed))
}

/// Write the signature of a file to FILE.sig.
pub fn sign(file: &Path, key_env: Option<&str>, key_file: Option<&Path>) -> Result<()> {
    let key = secret_key(key_env, key_file)?;
    let data = fs::read(file).with_context(|| format!("cannot read {}", file.display()))?;
    let signature = key.sign(&data);
    let output = file.with_added_extension("sig");
    root::write_atomic(&output, &format!("{}\n", encode(SIGNATURE, &signature.to_bytes())))?;
    println!("Wrote {}", output.display());
    Ok(())
}

/// The keys that may sign the index of this root.
pub fn trusted_keys(root: &Root) -> Result<Vec<VerifyingKey>> {
    let mut keys = parse_keys(BUILT_IN).context("invalid built-in key")?;
    let directory = root.resolve_dir(KEYS)?;
    if directory.is_dir() {
        for entry in fs::read_dir(&directory)? {
            let name = entry?.file_name();
            let path = root.resolve(Path::new(KEYS).join(&name))?;
            if path.extension().is_some_and(|extension| extension == "pub") {
                let text = fs::read_to_string(&path)
                    .with_context(|| format!("cannot read {}", path.display()))?;
                keys.extend(
                    parse_keys(&text)
                        .with_context(|| format!("invalid key in {}", path.display()))?,
                );
            }
        }
    }
    Ok(keys)
}

/// Check that one of the keys signed the data. A signature file can have several lines: while the
/// index is replaced, it has the signatures of the old and the new one, so that both are valid.
pub fn verify(data: &[u8], signatures: &str, keys: &[VerifyingKey]) -> Result<()> {
    let signatures = signatures
        .trim()
        .split('\n')
        .map(|line| Ok(Signature::from_bytes(&decode(SIGNATURE, line)?)))
        .collect::<Result<Vec<_>>>()?;
    ensure!(
        signatures
            .iter()
            .any(|signature| { keys.iter().any(|key| key.verify_strict(data, signature).is_ok()) }),
        "the signature does not match, or is not from a trusted key"
    );
    Ok(())
}

/// One key on each line, except for empty lines and comments.
fn parse_keys(text: &str) -> Result<Vec<VerifyingKey>> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| Ok(VerifyingKey::from_bytes(&decode(PUBLIC, line)?)?))
        .collect()
}

fn encode(prefix: &str, bytes: &[u8]) -> String {
    bytes.iter().fold(prefix.to_owned(), |text, byte| format!("{text}{byte:02x}"))
}

fn decode<const N: usize>(prefix: &str, text: &str) -> Result<[u8; N]> {
    let hex = text.trim().strip_prefix(prefix);
    let hex = hex.with_context(|| format!("it does not start with {prefix}"))?.as_bytes();
    ensure!(hex.len() == 2 * N, "it has the wrong length");
    let mut bytes = [0; N];
    for (byte, pair) in bytes.iter_mut().zip(hex.as_chunks::<2>().0) {
        // Not `from_str_radix`, which also accepts a sign.
        let digit = |c: u8| char::from(c).to_digit(16).context("it is not hexadecimal");
        *byte = u8::try_from(digit(pair[0])? * 16 + digit(pair[1])?)?;
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signed(key: &SigningKey, data: &[u8]) -> String {
        encode(SIGNATURE, &key.sign(data).to_bytes())
    }

    #[test]
    fn has_a_built_in_key() {
        assert_eq!(parse_keys(BUILT_IN).unwrap().len(), 1);
    }

    #[test]
    fn accepts_only_trusted_signatures_of_the_same_data() {
        let (key, other) = (SigningKey::from_bytes(&[1; 32]), SigningKey::from_bytes(&[2; 32]));
        let keys = [other.verifying_key(), key.verifying_key()];
        let signature = signed(&key, b"index");
        verify(b"index", &signature, &keys).unwrap();
        verify(b"index", &format!("{signature}\n"), &keys).unwrap();

        let both = format!("{}\n{signature}\n", signed(&other, b"old index"));
        verify(b"index", &both, &keys).unwrap();
        verify(b"old index", &both, &keys).unwrap();

        assert!(verify(b"new index", &both, &keys).is_err());
        assert!(verify(b"indeX", &signature, &keys).is_err());
        assert!(verify(b"index ", &signature, &keys).is_err());
        assert!(verify(b"index", &signature, &keys[..1]).is_err());
        assert!(verify(b"index", &signature, &[]).is_err());
    }

    #[test]
    fn rejects_malformed_signatures() {
        let key = SigningKey::from_bytes(&[1; 32]);
        let keys = [key.verifying_key()];
        let good = signed(&key, b"index");
        let mut flipped = good.clone().into_bytes();
        flipped[20] ^= 1;
        let flipped = String::from_utf8(flipped).unwrap();
        let bare = good.strip_prefix(SIGNATURE).unwrap();
        let zero = encode(SIGNATURE, &[0; 64]);
        let sign = good.replacen(":", ":+", 1);
        let junk = format!("{good}\njunk");
        for bad in
            ["", "\n", "<html>", bare, &good[..good.len() - 2], &flipped, &zero, &sign, &junk]
        {
            assert!(verify(b"index", bad, &keys).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn reads_key_files() {
        let line = encode(PUBLIC, SigningKey::from_bytes(&[1; 32]).verifying_key().as_bytes());
        assert_eq!(parse_keys(&format!("# comment\n\n{line}\n")).unwrap().len(), 1);
        assert!(parse_keys("junk").is_err());
        // A secret key in the wrong place.
        assert!(parse_keys(&encode(SECRET, &[1; 32])).is_err());
    }

    /// The first test vector of RFC 8032, so that other programs agree.
    #[test]
    fn follows_the_standard() {
        let seed = "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60";
        let public = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
        let seed = decode(SECRET, &format!("{SECRET}{seed}")).unwrap();
        let key = SigningKey::from_bytes(&seed);
        assert_eq!(encode("", key.verifying_key().as_bytes()), public);
        assert!(encode("", &key.sign(b"").to_bytes()).starts_with("e5564300c360ac72"));
    }
}
