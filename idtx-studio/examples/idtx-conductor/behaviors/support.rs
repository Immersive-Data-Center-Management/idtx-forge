//! Small allocation-free data contracts shared by the example behaviors.
//! These types intentionally retain only non-secret fields the UI needs.
use idtx_behavior_sdk::prelude::*;
use idtx_behavior_sdk::arrayvec::ArrayVec;

pub const CORE: &str = "http://localhost:8080";
pub const LOGIN_URL: &str = "http://localhost:8080/api/v1/auth/login";
pub const PAGE_SIZE: u32 = 4;
pub const SESSION_STATE: &str = "conductor.session_id";
pub const SIGNED_IN_STATE: &str = "conductor.signed_in";

/// Keep a catalog label inside its column without splitting a UTF-8 character.
/// IDs remain complete in the owned response objects used for selection.
pub fn label_prefix(text: &str, max_bytes: usize) -> &str {
    let mut end = text.len().min(max_bytes);
    while !text.is_char_boundary(end) { end -= 1; }
    &text[..end]
}

#[derive(Deserialize)]
#[serde(crate = "idtx_behavior_sdk::serde")]
struct Failure {
    #[serde(default)]
    message: ContextString<1024>,
}

/// Display the host's concrete failure reason without copying an entire body.
/// These lifecycle results contain diagnostics and identities, never tokens.
pub fn failure_message(response: &idtx_behavior_sdk::multiplayer::Response<'_>) -> ContextString<256> {
    use core::fmt::Write;
    let mut text = ContextString::new();
    if let Ok(failure) = response.decode::<Failure>() {
        if !failure.message.is_empty() {
            let _ = write!(text, "Core: {}", label_prefix(failure.message.as_str(), 108));
            return text;
        }
    }
    let _ = write!(text, "Core operation failed ({:?}). Refresh before retrying creation.", response.error);
    text
}

#[derive(Clone, Deserialize)]
#[serde(crate = "idtx_behavior_sdk::serde")]
pub struct Stage {
    pub stage_id: ContextString<256>,
    pub name: ContextString<256>,
    pub eligible: bool,
}

#[derive(Deserialize)]
#[serde(crate = "idtx_behavior_sdk::serde")]
pub struct StagePage {
    pub stages: ArrayVec<Stage, 4>,
    pub total: u32,
}

#[derive(Clone, Deserialize)]
#[serde(crate = "idtx_behavior_sdk::serde")]
pub struct Session {
    pub session_id: ContextString<256>,
    pub mode: ContextString<32>,
    #[serde(default)]
    pub client_count: u32,
}

impl Session {
    pub fn is_runtime(&self) -> bool { self.mode.as_str() == "collaborative_runtime" }
}

#[derive(Deserialize)]
#[serde(crate = "idtx_behavior_sdk::serde")]
pub struct SessionPage {
    pub sessions: ArrayVec<Session, 4>,
    pub total: u32,
}

/// Encode credentials without allocating or interpolating unescaped input.
/// The caller uses a stack buffer and drops it after request admission.
pub fn login_json<'a>(user: &str, password: &str, out: &'a mut [u8]) -> Option<&'a str> {
    let mut n = 0usize;
    let mut push = |bytes: &[u8]| -> Option<()> {
        out.get_mut(n..n.checked_add(bytes.len())?)?.copy_from_slice(bytes);
        n += bytes.len();
        Some(())
    };
    push(b"{\"username\":\"")?;
    for (i, value) in [user, password].iter().enumerate() {
        if i == 1 { push(b"\",\"password\":\"")?; }
        for byte in value.bytes() {
            match byte {
                b'"' => push(b"\\\"")?,
                b'\\' => push(b"\\\\")?,
                0..=31 => {
                    const HEX: &[u8] = b"0123456789abcdef";
                    push(&[b'\\', b'u', b'0', b'0', HEX[(byte >> 4) as usize], HEX[(byte & 15) as usize]])?;
                }
                _ => push(&[byte])?,
            }
        }
    }
    push(b"\"}")?;
    core::str::from_utf8(&out[..n]).ok()
}

/// A clickable keyboard made from ordinary widget fields. The three pages
/// cover printable ASCII; no native text-input or keyboard-layout API is needed.
pub const KEYS: [&[u8]; 3] = [
    b"abcdefghijklmnopqrstuvwxyz012345",
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZ6789_-",
    b" !\"#$%&'()*+,-./:;<=>?@[\\]^\x60{|}~",
];

pub fn keyboard_character(page: usize, uv: (f32, f32)) -> Option<u8> {
    let (u, v) = uv;
    if !u.is_finite() || !v.is_finite() || !(0.04..0.94).contains(&u) || !(0.46..0.78).contains(&v) {
        return None;
    }
    let column = ((u - 0.04) / 0.1125) as usize;
    let row = ((v - 0.46) / 0.08) as usize;
    KEYS.get(page)?.get(row * 8 + column).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_are_escaped_and_oversize_is_rejected() {
        let mut buffer = [0u8; 128];
        #[derive(Deserialize)]
        #[serde(crate = "idtx_behavior_sdk::serde")]
        struct Credentials { username: ContextString<32>, password: ContextString<32> }
        let encoded = login_json("a\"b", "c\\d\n", &mut buffer).unwrap();
        let decoded: Credentials = idtx_behavior_sdk::context::decode(encoded.as_bytes()).unwrap();
        assert_eq!(decoded.username.as_str(), "a\"b");
        assert_eq!(decoded.password.as_str(), "c\\d\n");
        assert!(login_json("user", "password", &mut [0u8; 8]).is_none());
    }

    #[test]
    fn keyboard_ignores_non_keys_and_covers_printable_ascii() {
        assert_eq!(keyboard_character(0, (0.05, 0.47)), Some(b'a'));
        assert_eq!(keyboard_character(0, (0.93, 0.77)), Some(b'5'));
        assert_eq!(keyboard_character(0, (0.05, 0.80)), None);
        assert_eq!(keyboard_character(0, (f32::NAN, 0.50)), None);
        for byte in 32..=126 { assert!(KEYS.iter().any(|page| page.contains(&byte))); }
    }
}
