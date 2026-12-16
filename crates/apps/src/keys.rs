// The keys a request must show, and the proof a server gives of itself.
// Invariants: the server's own key is 128 random bits from the operating system, new at every
// start, and is never put into a page (it lives in memory and in `.server.json`); a page gets
// a key made from the server's key and its app's name with HMAC-SHA-256, so it opens the API
// for that one app and says nothing about the server's key or another app's key; the proof a
// server gives to `running` is made the same way under another label, so a proof can never
// stand in for a page key; keys are compared in a time that does not depend on where they
// differ.
//
// Why a key for each app: a mini app's code runs in its page and can read whatever the page
// was given. With one key for all, any mini app could ask for a task in the name of an app
// the user allowed to use the computer.

use sha2::{Digest, Sha256};

/// The label under which page keys are made.
const PAGE_LABEL: &[u8] = b"opendive mini app page key v1\n";
/// The label under which a server proves it holds its key.
const PROOF_LABEL: &[u8] = b"opendive server proof v1\n";
/// SHA-256 works on blocks of this many bytes.
const BLOCK: usize = 64;

/// 128 random bits from the operating system, as 32 hex characters.
pub(crate) fn new_key() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|_| "This computer gave no random numbers for the key.".to_string())?;
    Ok(hex(&bytes))
}

/// True for what `new_key` and `page_key` make: 32 lower case hex characters.
pub(crate) fn looks_like_key(text: &str) -> bool {
    text.len() == 32
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The key the page of the app called `app` is given. It cannot be turned back into
/// `server_key` or into the key of another app.
pub(crate) fn page_key(server_key: &str, app: &str) -> String {
    let mac = hmac_sha256(server_key.as_bytes(), &[PAGE_LABEL, app.as_bytes()]);
    hex(&mac[..16])
}

/// What a server that holds `server_key` answers to `nonce`. A program that only took over
/// the server's port cannot make it.
pub(crate) fn proof(server_key: &str, nonce: &str) -> String {
    hex(&hmac_sha256(
        server_key.as_bytes(),
        &[PROOF_LABEL, nonce.as_bytes()],
    ))
}

/// Equal or not, in a time that does not depend on where the first difference is.
pub(crate) fn same_bytes(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let diff = a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y));
    std::hint::black_box(diff) == 0
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part);
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&hasher.finalize());
    out
}

/// HMAC-SHA-256 (RFC 2104) of the parts, one after the other. Written out here because the
/// hash is already in the build and the construction is two hashes; the test checks it against
/// the published vectors.
fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut block = [0u8; BLOCK];
    if key.len() > BLOCK {
        block[..32].copy_from_slice(&sha256(&[key]));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let inner_pad = block.map(|b| b ^ 0x36);
    let outer_pad = block.map(|b| b ^ 0x5c);
    let mut inner: Vec<&[u8]> = Vec::with_capacity(parts.len() + 1);
    inner.push(&inner_pad);
    inner.extend_from_slice(parts);
    let inner_hash = sha256(&inner);
    sha256(&[&outer_pad, &inner_hash])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_matches_the_published_vectors() {
        // RFC 4231, test cases 1, 2 and 6.
        assert_eq!(
            hex(&hmac_sha256(&[0x0b; 20], &[b"Hi There"])),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        assert_eq!(
            hex(&hmac_sha256(
                b"Jefe",
                &[b"what do ya want ", b"for nothing?"]
            )),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        assert_eq!(
            hex(&hmac_sha256(
                &[0xaa; 131],
                &[b"Test Using Larger Than Block-Size Key - Hash Key First"]
            )),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn a_key_is_32_hex_characters_and_new_each_time() {
        let a = new_key().unwrap();
        let b = new_key().unwrap();
        assert!(looks_like_key(&a));
        assert!(looks_like_key(&b));
        assert_ne!(a, b);
        for bad in [
            "",
            "abc",
            &a[..31],
            &format!("{a}0"),
            &a.to_ascii_uppercase()
                .replace(|c: char| c.is_ascii_digit(), "A"),
            "0123456789abcdef0123456789abcdeg",
            "0123456789abcdef 123456789abcdef",
        ] {
            assert!(!looks_like_key(bad), "{bad:?}");
        }
    }

    #[test]
    fn each_app_has_a_key_of_its_own() {
        let server = "0123456789abcdef0123456789abcdef";
        let focus = page_key(server, "focus-guard");
        assert!(looks_like_key(&focus));
        assert_eq!(
            focus,
            page_key(server, "focus-guard"),
            "the same every time"
        );
        assert_ne!(focus, server);
        assert_ne!(focus, page_key(server, "focus-guar"));
        assert_ne!(focus, page_key(server, "focus-guard2"));
        assert_ne!(
            focus,
            page_key("1123456789abcdef0123456789abcdef", "focus-guard"),
            "another server, another key"
        );
    }

    #[test]
    fn a_proof_is_not_a_page_key() {
        let server = "0123456789abcdef0123456789abcdef";
        let nonce = "ffffffffffffffffffffffffffffffff";
        let shown = proof(server, nonce);
        assert_eq!(shown.len(), 64);
        assert_eq!(shown, proof(server, nonce));
        assert_ne!(shown, proof(server, "fffffffffffffffffffffffffffffffe"));
        assert_ne!(shown, proof("1123456789abcdef0123456789abcdef", nonce));
        // Asking for a proof with an app's name as the nonce does not give that app's key.
        assert!(!proof(server, "focus-guard").starts_with(&page_key(server, "focus-guard")));
    }

    #[test]
    fn keys_are_compared_whole() {
        assert!(same_bytes(b"abc123", b"abc123"));
        assert!(!same_bytes(b"abc123", b"abc124"));
        assert!(!same_bytes(b"abc123", b"abc12"));
        assert!(!same_bytes(b"", b"abc123"));
        assert!(same_bytes(b"", b""));
    }
}
