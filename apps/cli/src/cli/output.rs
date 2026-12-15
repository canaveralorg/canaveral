use canaveral_sdk::types::{ServiceMemberOutput, ServiceStreamTail};
use serde::Deserialize;

/// The most bytes of text that a host keeps of one stream of a member.
const STREAM_TAIL_BYTES: usize = 4096;

#[derive(Deserialize)]
pub struct ReplicaOutput {
    #[serde(rename = "replica")]
    pub _replica: u16,
    #[serde(flatten)]
    pub tail: Tail,
}

#[derive(Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Tail {
    Running {
        members: Vec<ServiceMemberOutput>,
    },
    Exited {
        members: Vec<ServiceMemberOutput>,
    },
    #[serde(rename = "tail_gone")]
    Gone,
    HostUnreachable,
    OutputBusy,
}

/// Whether a member's output is one that a host can send: a member name of
/// at most 63 lowercase letters, digits and hyphens that starts with a letter,
/// and two streams whose text is no longer than a tail and escapes every
/// terminal control.
pub fn member_is_safe(member: &ServiceMemberOutput) -> bool {
    let name = &member.member;
    name.len() <= 63
        && name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        && is_escaped(&member.stdout)
        && is_escaped(&member.stderr)
}

/// Whether the text of a tail fits and holds each terminal control only as a
/// `\u{...}` escape, as the host writes it.
fn is_escaped(tail: &ServiceStreamTail) -> bool {
    if tail.text.len() > STREAM_TAIL_BYTES {
        return false;
    }
    let mut chars = tail.text.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            let Some(rest) = chars.as_str().strip_prefix("u{") else {
                return false;
            };
            let Some((hex, after)) = rest.split_once('}') else {
                return false;
            };
            let Some(value) = u32::from_str_radix(hex, 16).ok().and_then(char::from_u32) else {
                return false;
            };
            if !terminal_control(value)
                || !value
                    .escape_unicode()
                    .skip(3)
                    .take(hex.len())
                    .eq(hex.chars())
                || value.escape_unicode().len() != hex.len() + 4
            {
                return false;
            }
            chars = after.chars();
        } else if terminal_control(ch) {
            return false;
        }
    }
    true
}

/// Terminal controls and invisible Unicode formatting characters, which a
/// host escapes before an operator client renders the text.
fn terminal_control(ch: char) -> bool {
    ch == '\\'
        || ch.is_control()
        || matches!(ch,
            '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}'
            | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}'
            | '\u{e0000}'..='\u{e007f}' | '\u{e0100}'..='\u{e01ef}')
}
