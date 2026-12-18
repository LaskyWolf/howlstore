//! What a repository install or removal changes besides the package asked for, said in words before it starts.

use crate::leftovers::format_size;

/// One package an operation installs or removes. `bytes`: download size for an install, installed size for a removal.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub name: String,
    pub version: String,
    pub bytes: u64,
}

/// Names shown in a sentence before "and N more".
const SHOWN: usize = 6;

/// Lines of `pacman --print-format "%n\t%v\t%s"` or `expac "%n\t%v\t%m"`; lines without a tab are skipped.
pub fn parse_changes(out: &str) -> Vec<Change> {
    out.lines()
        .filter_map(|line| {
            let mut parts = line.split('\t');
            let (name, version) = (parts.next()?.trim(), parts.next()?.trim());
            let bytes = parts.next().and_then(|b| b.trim().parse().ok()).unwrap_or(0);
            (!name.is_empty()).then(|| Change { name: name.into(), version: version.into(), bytes })
        })
        .collect()
}

/// "Also installs 2 packages it needs: gsl and mlt. Download: 4.4 MB in all." for the packages besides `name`; "" when
/// the install brings nothing else.
pub fn install_text(name: &str, changes: &[Change]) -> String {
    let others: Vec<&Change> = changes.iter().filter(|c| c.name != name).collect();
    if others.is_empty() {
        return String::new();
    }
    let total: u64 = changes.iter().map(|c| c.bytes).sum();
    format!("Also installs {} it needs: {}. Download: {} in all.", count(others.len()), names(&others), format_size(total))
}

/// The removal option's words: "Also remove 3 dependencies nothing else needs: mpv, glfw and luajit (frees 52 MB)", or
/// the plain option text when no dependency would go.
pub fn unused_option_text(name: &str, changes: &[Change]) -> String {
    let others: Vec<&Change> = changes.iter().filter(|c| c.name != name).collect();
    if others.is_empty() {
        return "Also remove dependencies nothing else needs (none now)".into();
    }
    let freed: u64 = others.iter().map(|c| c.bytes).sum();
    let what = if others.len() == 1 { "1 dependency".to_string() } else { format!("{} dependencies", others.len()) };
    format!("Also remove {what} nothing else needs: {} (frees {})", names(&others), format_size(freed))
}

fn count(n: usize) -> String {
    if n == 1 { "1 package".into() } else { format!("{n} packages") }
}

/// "a, b and c", or "a, b, c, d, e, f and 3 more".
fn names(changes: &[&Change]) -> String {
    let shown: Vec<&str> = changes.iter().take(SHOWN).map(|c| c.name.as_str()).collect();
    let rest = changes.len() - shown.len();
    match (shown.split_last(), rest) {
        (Some((last, [])), 0) => (*last).to_string(),
        (Some((last, first)), 0) => format!("{} and {last}", first.join(", ")),
        _ => format!("{} and {rest} more", shown.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(name: &str, bytes: u64) -> Change {
        Change { name: name.into(), version: "1".into(), bytes }
    }

    #[test]
    fn reads_print_format_lines() {
        let out = "gsl\t2.9-1\t2164094\nwarning: something\nmlt\t7.42.0-4\n";
        let changes = parse_changes(out);
        assert_eq!(changes[0], Change { name: "gsl".into(), version: "2.9-1".into(), bytes: 2164094 });
        assert_eq!(changes[1], Change { name: "mlt".into(), version: "7.42.0-4".into(), bytes: 0 });
        assert_eq!(changes.len(), 2);
    }

    #[test]
    fn install_words_list_only_what_comes_along() {
        assert_eq!(install_text("krita", &[change("krita", 1 << 20)]), "");
        let along = [change("gsl", 1 << 20), change("krita", 1 << 20)];
        assert_eq!(install_text("krita", &along), "Also installs 1 package it needs: gsl. Download: 2.0 MB in all.");
        let many: Vec<Change> = (0..8).map(|i| change(&format!("p{i}"), 0)).collect();
        assert!(install_text("krita", &many).starts_with("Also installs 8 packages it needs: p0, p1, p2, p3, p4, p5 and 2 more."));
    }

    #[test]
    fn removal_option_names_the_dependencies_that_go() {
        assert_eq!(unused_option_text("app", &[change("app", 9)]), "Also remove dependencies nothing else needs (none now)");
        let going = [change("app", 1), change("mpv", 1 << 20), change("glfw", 1 << 20)];
        assert_eq!(unused_option_text("app", &going), "Also remove 2 dependencies nothing else needs: mpv and glfw (frees 2.0 MB)");
    }
}
