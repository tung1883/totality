//! Command line of the Totality app: `Totality.exe [--background] [--search <query>]`.

/// What a launch asks for.
#[derive(Debug, Default, PartialEq, Eq, Clone)]
pub struct Launch {
    /// start hidden in the tray (what autostart passes)
    pub background: bool,
    /// open the quick search window with this text
    pub search: Option<String>,
    /// relaunched elevated — skip handing over to any running instance
    pub relaunch: bool,
}

/// Parse the arguments after the program name. Unknown arguments are ignored (Windows or a shell may add some).
/// `--search` takes the rest of the line as the query, so `Totality.exe --search my report` searches "my report".
pub fn parse(args: &[String]) -> Launch {
    let mut l = Launch::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--background" => l.background = true,
            "--relaunch" => l.relaunch = true,
            "--search" | "-s" => {
                let q = args[i + 1..].iter().take_while(|a| !a.starts_with("--")).cloned().collect::<Vec<_>>();
                i += q.len();
                l.search = Some(q.join(" "));
            }
            a if a.starts_with("--search=") => l.search = Some(a["--search=".len()..].to_string()),
            _ => {}
        }
        i += 1;
    }
    l
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(a: &[&str]) -> Launch {
        parse(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn flags_and_query() {
        assert_eq!(p(&[]), Launch::default());
        assert_eq!(p(&["--background"]), Launch { background: true, search: None, ..Default::default() });
        assert_eq!(p(&["--search", "report", "2026"]), Launch { background: false, search: Some("report 2026".into()), ..Default::default() });
        assert_eq!(p(&["--background", "--search", "ext:pdf", "--unknown"]), Launch { background: true, search: Some("ext:pdf".into()), ..Default::default() });
        assert_eq!(p(&["--search=a b"]), Launch { background: false, search: Some("a b".into()), ..Default::default() });
        assert_eq!(p(&["--search"]), Launch { background: false, search: Some(String::new()), ..Default::default() }); // opens the window, no text
        assert_eq!(p(&["--weird", "x"]), Launch::default());
    }
}
