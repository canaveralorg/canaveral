use canaveral_sdk::types::{ServiceMemberOutput, ServiceStreamTail};
use serde::Deserialize;
use serde_json::Value;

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

/// Whether every member of a replica's output holds only the fields a host
/// sends: `member`, `stdout` and `stderr`, and in each stream `text` and
/// `truncated`. The CLI prints the response as it came, so an extra field
/// would reach the terminal without the escape check.
pub fn members_have_known_fields(replica: &Value) -> bool {
    let Some(members) = replica.get("members") else {
        return true;
    };
    let Some(members) = members.as_array() else {
        return false;
    };
    members.iter().all(|member| {
        member.as_object().is_some_and(|fields| {
            fields.iter().all(|(key, value)| match key.as_str() {
                "member" => true,
                "stdout" | "stderr" => value.as_object().is_some_and(|stream| {
                    stream.keys().all(|key| key == "text" || key == "truncated")
                }),
                _ => false,
            })
        })
    })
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

#[cfg(test)]
mod tests {
    use super::*;
    use canaveral_domain::container_output::{self as domain, MemberOutput, StreamTail};

    /// Characters on and around every range that `terminal_control` names,
    /// so the CLI's copy of the check cannot drift from the one the host
    /// escapes output with.
    fn corpus() -> Vec<char> {
        let edges: [(u32, u32); 14] = [
            (0x00, 0x1f),
            (0x7f, 0x9f),
            (0xad, 0xad),
            (0x34f, 0x34f),
            (0x61c, 0x61c),
            (0x180b, 0x180f),
            (0x200b, 0x200f),
            (0x2028, 0x202e),
            (0x2060, 0x206f),
            (0xfe00, 0xfe0f),
            (0xfeff, 0xfeff),
            (0xfff9, 0xfffb),
            (0xe0000, 0xe007f),
            (0xe0100, 0xe01ef),
        ];
        let mut chars = vec!['\\', 'a', '{', '}', 'u', '\u{e9}', '\u{1f600}'];
        for (low, high) in edges {
            for code in low.saturating_sub(1)..=high + 1 {
                chars.extend(char::from_u32(code));
            }
        }
        chars
    }

    fn both(text: String, member: &str) -> (bool, bool) {
        let cli = ServiceMemberOutput {
            member: member.into(),
            stdout: ServiceStreamTail {
                text: text.clone(),
                truncated: false,
            },
            stderr: ServiceStreamTail {
                text: String::new(),
                truncated: false,
            },
        };
        let host = MemberOutput {
            member: member.into(),
            stdout: StreamTail {
                text,
                truncated: false,
            },
            stderr: StreamTail {
                text: String::new(),
                truncated: false,
            },
        };
        (
            member_is_safe(&cli),
            host.within_limit() && host.stdout.is_escaped() && host.stderr.is_escaped(),
        )
    }

    #[test]
    fn member_check_agrees_with_the_host_escape() {
        assert_eq!(STREAM_TAIL_BYTES, domain::STREAM_TAIL_BYTES);
        for ch in corpus() {
            let raw = ch.to_string();
            let mut escaped = StreamTail {
                text: raw.clone(),
                truncated: false,
            };
            escaped.escape_controls();
            let padded = format!("\\u{{{:04x}}}", ch as u32);
            let upper = format!("\\u{{{:X}}}", ch as u32);
            for text in [raw, escaped.text, padded, upper] {
                let (cli, host) = both(text.clone(), "web");
                assert_eq!(cli, host, "text {text:?}");
            }
        }
        for text in [
            "\\u{}".to_string(),
            "\\u{1b".to_string(),
            "\\x1b".to_string(),
            "\\u{110000}".to_string(),
            "a".repeat(STREAM_TAIL_BYTES),
            "a".repeat(STREAM_TAIL_BYTES + 1),
            "\\u{1b}".repeat(STREAM_TAIL_BYTES / 6),
            "\\u{1b}".repeat(STREAM_TAIL_BYTES / 6 + 1),
        ] {
            let (cli, host) = both(text.clone(), "web");
            assert_eq!(cli, host, "text of {} bytes", text.len());
        }
        let long = "a".repeat(63);
        let too_long = "a".repeat(64);
        for name in [
            "", "web", "w", "web-1", "1web", "-web", "Web", "we_b", "wéb", &long, &too_long,
        ] {
            assert_eq!(
                both(String::new(), name).0,
                both(String::new(), name).1,
                "name {name:?}"
            );
        }
    }

    #[test]
    fn members_with_unknown_fields_are_refused() {
        let member = serde_json::json!({"member":"web",
            "stdout":{"text":"", "truncated":false},
            "stderr":{"text":"", "truncated":false}});
        assert!(members_have_known_fields(
            &serde_json::json!({"members":[member.clone()]})
        ));
        assert!(members_have_known_fields(
            &serde_json::json!({"state":"output_busy"})
        ));
        let mut extra = member.clone();
        extra["extra"] = "\x1b[2J".into();
        assert!(!members_have_known_fields(
            &serde_json::json!({"members":[extra]})
        ));
        let mut raw = member.clone();
        raw["stdout"]["raw"] = "\x1b[2J".into();
        assert!(!members_have_known_fields(
            &serde_json::json!({"members":[raw]})
        ));
        assert!(!members_have_known_fields(
            &serde_json::json!({"members":{}})
        ));
        assert!(!members_have_known_fields(
            &serde_json::json!({"members":[member, 1]})
        ));
    }
}
