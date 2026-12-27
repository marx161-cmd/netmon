//! What the viewer remembers between runs: which machines are folded (by name).

/// Names of the folded machines from the state file's text. Lines it does not know are skipped.
pub fn parse(text: &str) -> Vec<String> {
    text.lines().filter_map(|l| l.strip_prefix("folded ")).map(str::trim).filter(|n| !n.is_empty()).map(String::from).collect()
}

pub fn render(folded: &[String]) -> String {
    folded.iter().map(|n| format!("folded {n}\n")).collect()
}

/// Whether a machine starts folded. The Pixel always does: its collector runs only while its panel is open,
/// so it must never be reopened without the owner doing it.
pub fn starts_folded(name: &str, saved: &[String]) -> bool {
    name == "pixel" || saved.iter().any(|n| n == name)
}


/// The state file: `$XDG_CONFIG_HOME/netmon/state`, else `~/.config/netmon/state`.
pub fn path_in(config_home: Option<String>, home: Option<String>) -> Option<std::path::PathBuf> {
    let base = match config_home.filter(|c| !c.is_empty()) {
        Some(c) => std::path::PathBuf::from(c),
        None => std::path::PathBuf::from(home?).join(".config"),
    };
    Some(base.join("netmon").join("state"))
}

pub fn path() -> Option<std::path::PathBuf> {
    path_in(std::env::var("XDG_CONFIG_HOME").ok(), std::env::var("HOME").ok())
}

/// Folded machine names from the file; none when it is missing or unreadable.
pub fn load(file: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(file).map(|t| parse(&t)).unwrap_or_default()
}

/// Written beside the file and renamed over it, so a crash never leaves half a file.
pub fn save(file: &std::path::Path, folded: &[String]) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = file.with_extension("tmp");
    std::fs::write(&tmp, render(folded))?;
    std::fs::rename(&tmp, file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let names = vec!["comintern".to_string(), "my box".to_string()];
        assert_eq!(parse(&render(&names)), names);
        assert_eq!(render(&[]), "");
    }
    #[test]
    fn junk_is_ignored() {
        assert_eq!(parse("# netmon\n\nfolded comintern\nzoom 3\nfolded \nfolded  spaced  \n"), vec!["comintern".to_string(), "spaced".to_string()]);
        assert!(parse("").is_empty());
    }
    #[test]
    fn pixel_always_starts_folded() {
        // the Pixel's collector only runs while its panel is open: never reopen it by itself
        assert!(starts_folded("pixel", &[]));
        assert!(starts_folded("comintern", &["comintern".to_string()]));
        assert!(!starts_folded("comrade", &["comintern".to_string()]));
    }

    #[test]
    fn file_lives_under_the_config_dir() {
        assert_eq!(path_in(Some("/x/cfg".into()), Some("/home/u".into())), Some("/x/cfg/netmon/state".into()));
        assert_eq!(path_in(None, Some("/home/u".into())), Some("/home/u/.config/netmon/state".into()));
        assert_eq!(path_in(Some("".into()), Some("/home/u".into())), Some("/home/u/.config/netmon/state".into()));
        assert_eq!(path_in(None, None), None);
    }
    #[test]
    fn save_then_load() {
        let dir = std::env::temp_dir().join(format!("netmon-state-test-{}", std::process::id()));
        let file = dir.join("deep").join("state");
        assert!(load(&file).is_empty(), "a missing file is no folds");
        save(&file, &["comintern".to_string()]).unwrap();
        assert_eq!(load(&file), vec!["comintern".to_string()]);
        save(&file, &[]).unwrap();
        assert!(load(&file).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}
