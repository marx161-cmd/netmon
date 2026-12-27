//! Choosing between pixel graphs and braille.

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Choice {
    Auto,
    Kitty,
    Text,
}

pub fn parse_choice(s: &str) -> Option<Choice> {
    match s {
        "auto" => Some(Choice::Auto),
        "kitty" => Some(Choice::Kitty),
        "text" => Some(Choice::Text),
        _ => None,
    }
}

/// `flag`: --graphics. `env`: NETMON_GRAPHICS. `probe` asks the terminal and is only called when nothing else
/// decides. Inside tmux the terminal cannot be asked, so `auto` means text there. `no_placeholders`: the
/// terminal is known to answer the probe without drawing placeholder cells (see `lacks_placeholders`).
pub fn use_kitty(flag: Choice, env: Option<&str>, in_tmux: bool, no_placeholders: bool, probe: &mut dyn FnMut() -> bool) -> bool {
    match flag {
        Choice::Text => false,
        Choice::Kitty => true,
        Choice::Auto => match env.and_then(parse_choice) {
            Some(Choice::Kitty) => true,
            Some(Choice::Text) => false,
            _ => !in_tmux && !no_placeholders && probe(),
        },
    }
}

/// Terminals that speak the kitty graphics protocol but not its Unicode placeholders: they would answer the
/// probe and then show a box character in every graph cell. From KONSOLE_VERSION and TERM_PROGRAM.
pub fn lacks_placeholders(konsole_version: Option<&str>, term_program: Option<&str>) -> bool {
    konsole_version.is_some() || term_program == Some("WezTerm")
}

/// --cores image|text|auto: Some(Some(as_text)) for a fixed choice, Some(None) for auto, None if not understood.
pub fn parse_cores(s: &str) -> Option<Option<bool>> {
    match s {
        "auto" => Some(None),
        "image" => Some(Some(false)),
        "text" => Some(Some(true)),
        _ => None,
    }
}

/// The per-core strips are most of the image traffic: over ssh they stay braille unless asked otherwise.
pub fn cores_as_text(flag: Option<bool>, over_ssh: bool) -> bool {
    flag.unwrap_or(over_ssh)
}

/// Pixel size of one cell; (0, 0) when the terminal does not report its size in pixels.
pub fn cell_px(cols: u16, rows: u16, width_px: u16, height_px: u16) -> (u16, u16) {
    if cols == 0 || rows == 0 || width_px == 0 || height_px == 0 { (0, 0) } else { (width_px / cols, height_px / rows) }
}

/// The reply to `kitty::QUERY` is complete once the device-attributes answer (ESC [ ? ... c) has arrived.
pub fn reply_complete(reply: &[u8]) -> bool {
    reply.windows(3).position(|w| w == b"\x1b[?").is_some_and(|i| reply[i..].contains(&b'c'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_wins() {
        let mut called = false;
        let mut p = || {
            called = true;
            true
        };
        assert!(!use_kitty(Choice::Text, Some("kitty"), false, false, &mut p));
        assert!(use_kitty(Choice::Kitty, Some("text"), true, true, &mut p));
        assert!(!called);
    }
    #[test]
    fn auto_follows_env_then_tmux_then_probe() {
        assert!(use_kitty(Choice::Auto, Some("kitty"), true, false, &mut || false));
        assert!(!use_kitty(Choice::Auto, Some("text"), false, false, &mut || true));
        assert!(!use_kitty(Choice::Auto, None, true, false, &mut || true));
        assert!(use_kitty(Choice::Auto, None, false, false, &mut || true));
        assert!(!use_kitty(Choice::Auto, None, false, false, &mut || false));
        // an unknown value in the environment is ignored
        assert!(use_kitty(Choice::Auto, Some("sixel"), false, false, &mut || true));
    }
    #[test]
    fn auto_never_trusts_a_terminal_without_placeholders() {
        // Konsole and WezTerm answer the probe but do not draw placeholder cells: they would show garbage
        assert!(!use_kitty(Choice::Auto, None, false, true, &mut || true));
        assert!(use_kitty(Choice::Auto, Some("kitty"), false, true, &mut || false), "asked for by name: obey");
        assert!(lacks_placeholders(Some("260403"), None));
        assert!(lacks_placeholders(None, Some("WezTerm")));
        assert!(!lacks_placeholders(None, Some("ghostty")));
        assert!(!lacks_placeholders(None, None));
    }
    #[test]
    fn parse() {
        assert_eq!(parse_choice("kitty"), Some(Choice::Kitty));
        assert_eq!(parse_choice("text"), Some(Choice::Text));
        assert_eq!(parse_choice("auto"), Some(Choice::Auto));
        assert_eq!(parse_choice("sixel"), None);
    }
    #[test]
    fn cores_follow_flag_then_ssh() {
        assert_eq!(parse_cores("image"), Some(Some(false)));
        assert_eq!(parse_cores("text"), Some(Some(true)));
        assert_eq!(parse_cores("auto"), Some(None));
        assert_eq!(parse_cores("x"), None);
        assert!(cores_as_text(None, true));
        assert!(!cores_as_text(None, false));
        assert!(!cores_as_text(Some(false), true));
        assert!(cores_as_text(Some(true), false));
    }
    #[test]
    fn cell_size_from_window() {
        assert_eq!(cell_px(100, 50, 1600, 1600), (16, 32));
        assert_eq!(cell_px(100, 50, 0, 0), (0, 0));
        assert_eq!(cell_px(0, 0, 1600, 1600), (0, 0));
    }
    #[test]
    fn probe_reply_ends_with_device_attributes() {
        assert!(!reply_complete(b""));
        assert!(!reply_complete(b"\x1b_Gi=31;OK\x1b\\"));
        assert!(!reply_complete(b"\x1b[?62;"));
        assert!(reply_complete(b"\x1b_Gi=31;OK\x1b\\\x1b[?62;4c"));
        assert!(reply_complete(b"\x1b[?1;2c"));
    }
}
