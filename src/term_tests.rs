use super::*;
use crate::test_support::{calls, env};

fn term(kind: Kind, own: Option<&str>) -> Term {
    Term { kind, own: own.map(str::to_string) }
}

fn s(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| w.to_string()).collect()
}

#[test]
fn detection_order_and_the_config_override() {
    let with = |pairs: &'static [(&'static str, &'static str)]| move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string());
    let both = &[("TMUX", "/tmp/tmux-501/default,1,0"), ("TMUX_PANE", "%3"), ("REX_BLOCK", "block:me")];
    // tmux is the inner layer, so it wins even inside a Rex pane.
    assert_eq!(Term::detect("auto", with(both)), term(Kind::Tmux, Some("%3")));
    assert_eq!(Term::detect("auto", with(&[("REX_BLOCK", "block:me")])), term(Kind::Rex, Some("block:me")));
    assert_eq!(Term::detect("auto", with(&[])), term(Kind::Plain, None));
    assert_eq!(Term::detect("auto", with(&[("TMUX", ""), ("REX_BLOCK", "")])), term(Kind::Plain, None), "empty counts as unset");
    // The setting overrides what the environment says; the own pane still comes from the environment.
    assert_eq!(Term::detect("rex", with(both)), term(Kind::Rex, Some("block:me")));
    assert_eq!(Term::detect("plain", with(both)), term(Kind::Plain, None));
    assert_eq!(Term::detect("tmux", with(&[])), term(Kind::Tmux, None));
    assert_eq!((term(Kind::Rex, None).name(), term(Kind::Tmux, None).name(), term(Kind::Plain, None).name()), (Some("Rex"), Some("tmux"), None));
}

#[test]
fn open_new_issues_exactly_the_right_command() {
    env();
    let claude = s(&["/bin/claude", "--resume", "abc"]);
    let rex = term(Kind::Rex, None).open_new("/w/app", "Fix login", &claude).unwrap();
    assert!(rex[0].ends_with("fake-rex"));
    assert_eq!(rex[1..], s(&["run", "--cwd", "/w/app", "--label", "Fix login", "--", "/bin/claude", "--resume", "abc"]));
    assert!(!rex.contains(&"--interactive".to_string()), "interactive shells can swallow the command");
    let tmux = term(Kind::Tmux, None).open_new("/w/app", "Fix login", &claude).unwrap();
    assert!(tmux[0].ends_with("fake-tmux"));
    assert_eq!(tmux[1..], s(&["new-window", "-n", "Fix login", "-c", "/w/app", "--", "/bin/claude", "--resume", "abc"]));
    assert_eq!(term(Kind::Tmux, None).open_new("", "x", &claude).unwrap()[1..], s(&["new-window", "-n", "x", "--", "/bin/claude", "--resume", "abc"]), "no folder known: none is passed");
    assert_eq!(term(Kind::Plain, None).open_new("/w/app", "Fix login", &claude), None, "a plain terminal has no window to open");
}

#[test]
fn hostile_names_and_folders_stay_single_arguments() {
    env();
    let claude = s(&["/bin/claude", "--resume", "abc"]);
    let (name, dir) = ("it's \"done\"; rm -rf ~ $(reboot) `id` #(touch /tmp/x)", "/w/my dir/it's #{pane_pid}");
    // Nothing goes through a shell, so each value is one argument, unchanged.
    let rex = term(Kind::Rex, None).open_new(dir, name, &claude).unwrap();
    assert_eq!((rex[3].as_str(), rex[5].as_str(), rex.len()), (dir, name, 10));
    // tmux expands #{...} and runs #(...) in a window name and a start folder: # is doubled, which tmux reads as a literal #.
    let tmux = term(Kind::Tmux, None).open_new(dir, name, &claude).unwrap();
    assert_eq!(tmux[3], "it's \"done\"; rm -rf ~ $(reboot) `id` ##(touch /tmp/x)");
    assert_eq!((tmux[5].as_str(), tmux.len()), ("/w/my dir/it's ##{pane_pid}", 10));
}

#[test]
fn tmux_reads_names_and_folders_literally() {
    env();
    let claude = s(&["/bin/claude", "--resume", "abc"]);
    let made = |label: &str, dir: &str| {
        let args = term(Kind::Tmux, Some("%1")).open_new(dir, label, &claude).unwrap();
        assert_eq!((args[2].as_str(), args[4].as_str(), args.len()), ("-n", "-c", 10), "{args:?}");
        (args[3].clone(), args[5].clone())
    };
    let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
    // A last ; would end the tmux command there ("unknown command: -c"); tmux reads \; as a plain ;.
    assert_eq!(made("tidy up main();", "/w/semi;"), pair("tidy up main()\\;", "/w/semi\\;"));
    assert_eq!(made(";", "/w/a;b"), pair("\\;", "/w/a;b"), "only a last ; matters");
    assert_eq!(made("a\\;", "/w"), pair("a\\\\;", "/w"), "tmux turns \\\\; back into \\;");
    // #[...] is a style, which tmux does not expand here: doubling it would change the name and
    // send the window to a folder that does not exist. Every other # is doubled.
    assert_eq!(made("hash#[fg=red]x", "/w/a#[fg=red]b"), pair("hash#[fg=red]x", "/w/a#[fg=red]b"));
    assert_eq!(made("#[b]#(id)#{x}#S#", "/w/x#[y]#(z);"), pair("#[b]##(id)##{x}##S##", "/w/x#[y]##(z)\\;"));
    assert_eq!(made("##[", "/w"), pair("###[", "/w"));
}

#[test]
fn finds_the_hosting_pane_but_never_its_own() {
    env();
    let me = std::process::id() as i32;
    let mine = HashSet::from([12345, me]);
    let nobody = HashSet::from([999_999]);
    for (kind, host, other) in [(Kind::Rex, "block:host", "block:other"), (Kind::Tmux, "%7", "%0")] {
        assert_eq!(term(kind, Some(other)).find(&mine).as_deref(), Some(host));
        assert_eq!(term(kind, Some(host)).find(&mine), None, "never focal's own pane");
        assert_eq!(term(kind, None).find(&nobody), None);
    }
    assert_eq!(term(Kind::Rex, None).find(&mine).as_deref(), Some("block:host"), "Rex outside a pane of its own");
    assert_eq!(term(Kind::Plain, None).find(&mine), None);
    assert!(calls().contains(&"tmux list-panes -a -F #{pane_id} #{pane_pid}".to_string()));
    assert!(calls().contains(&"rex block call process {} -b block:host".to_string()));
}

/// What close goes by: a pane whose own program is the session, or a shell that started it.
#[test]
fn host_also_says_which_process_the_pane_launched() {
    env();
    let me = std::process::id() as i32;
    let (tmux_pane, rex_pane) = crate::test_support::own_pane(424_242);
    for (kind, shell, own) in [(Kind::Tmux, "%7", tmux_pane), (Kind::Rex, "block:host", rex_pane)] {
        assert_eq!(term(kind, Some("x")).host(&HashSet::from([me, 55])), Some((shell.to_string(), me)), "started from a shell in the pane");
        assert_eq!(term(kind, Some("x")).host(&HashSet::from([424_242])), Some((own.clone(), 424_242)), "the pane's own program");
        assert_eq!(term(kind, Some(own.as_str())).host(&HashSet::from([424_242])), None, "never focal's own pane");
    }
    assert_eq!(term(Kind::Plain, None).host(&HashSet::from([me])), None);
}

/// A terminal command that hangs must not hang the screen: no answer in time is "no pane".
#[test]
fn a_question_to_the_terminal_has_a_time_limit() {
    let soon = || Instant::now() + Duration::from_millis(300);
    assert_eq!(stdout_of(&["echo", "%1 42"], soon()).as_deref(), Some(&b"%1 42\n"[..]));
    let asked = Instant::now();
    assert_eq!(stdout_of(&["sh", "-c", "sleep 5; echo too-late"], soon()), None);
    assert!(asked.elapsed() < Duration::from_secs(2), "it gave up at the limit, after {:?}", asked.elapsed());
    assert_eq!(stdout_of(&["/no/such/terminal"], soon()), None);
    assert!(QUERY_LIMIT <= Duration::from_secs(3));
}

#[test]
fn focus_and_close_issue_exactly_the_right_commands() {
    env();
    assert_eq!(term(Kind::Rex, None).focus("block:f1"), Ok(()));
    assert_eq!(term(Kind::Rex, None).close("block:c1"), Ok(()));
    assert_eq!(term(Kind::Tmux, None).focus("%31"), Ok(()));
    assert_eq!(term(Kind::Tmux, None).close("%32"), Ok(()));
    for want in ["rex block focus block:f1", "rex block close block:c1", "tmux switch-client -t %31", "tmux kill-pane -t %32"] {
        assert!(calls().contains(&want.to_string()), "missing: {want}");
    }
    assert!(term(Kind::Plain, None).focus("x").is_err() && term(Kind::Plain, None).close("x").is_err());
}

#[test]
fn a_pane_that_is_already_gone_counts_as_closed() {
    env();
    assert_eq!(term(Kind::Rex, None).close("block:gone"), Ok(()));
    assert_eq!(term(Kind::Tmux, None).close("%9"), Ok(()));
    // Any other failure is reported, also one that happens to say "not found".
    assert!(term(Kind::Tmux, None).close("FAILME").unwrap_err().0.contains("no window for you"));
    assert!(term(Kind::Tmux, None).close("%cnf").unwrap_err().0.contains("command not found"));
    assert!(term(Kind::Rex, None).close("block:cnf").unwrap_err().0.contains("command not found"));
    // With no client attached tmux cannot switch: its reason is passed on.
    assert!(term(Kind::Tmux, None).focus("%nc").unwrap_err().0.contains("no current client"));
}

#[test]
fn tmux_without_a_known_own_pane_touches_no_pane() {
    env();
    // Forced `kind = "tmux"` outside tmux, or TMUX_PANE stripped: focal cannot tell which pane is
    // its own, so it finds none (and so never closes or switches to one).
    let blind = term(Kind::Tmux, None);
    assert_eq!(blind.find(&HashSet::from([std::process::id() as i32])), None);
    assert_eq!((blind.panes(), blind.name()), (None, Some("tmux")), "it can still open a new window");
    assert_eq!((term(Kind::Tmux, Some("%1")).panes(), term(Kind::Rex, None).panes(), term(Kind::Plain, None).panes()), (Some("tmux"), Some("Rex"), None));
}

#[test]
fn its_own_pane_is_never_focused_or_closed() {
    env();
    for (kind, own) in [(Kind::Rex, "block:own-77"), (Kind::Tmux, "%7777")] {
        let t = term(kind, Some(own));
        assert!(t.focus(own).unwrap_err().0.contains("own pane"));
        assert!(t.close(own).unwrap_err().0.contains("own pane"));
        assert!(!calls().iter().any(|c| c.contains(own)), "nothing was asked of the terminal");
    }
}

#[test]
fn the_printed_command_survives_a_real_shell() {
    let claude = s(&["/opt/my tools/claude", "--resume", "abc-123"]);
    assert_eq!(shell_line("/w/app", &s(&["/bin/claude", "--resume", "abc-123"])), "cd -- /w/app && /bin/claude --resume abc-123");
    assert_eq!(shell_line("/w/it's here", &claude), r"cd -- '/w/it'\''s here' && '/opt/my tools/claude' --resume abc-123");
    // zsh expands a word that starts with = or ~.
    assert_eq!(shell_line("~x", &s(&["=ls", "a=b", "~"])), "cd -- '~x' && '=ls' a=b '~'");
    assert_eq!(shell_line("", &s(&["claude", "--resume", "x"])), "claude --resume x", "no folder known");
    // Hand each tricky word to a real shell and read it back unchanged.
    let words = s(&["it's", "a \"b\" c", "$(reboot)", "`id`", "a;b|c&d", "~", "*", "", "tab\there", "new\nline", "-n", "é ü", "'", "''", "back\\slash", "#x", "!!"]);
    let line = format!("printf '%s\\0' {}", shell_line("", &words));
    let out = std::process::Command::new("sh").args(["-c", &line]).output().unwrap();
    let back: Vec<String> = String::from_utf8_lossy(&out.stdout).split_terminator('\0').map(str::to_string).collect();
    assert_eq!(back, words);
    // And the folder: `cd` really lands in a folder with a space and a quote in its name.
    let dir = env().join("it's a dir");
    std::fs::create_dir_all(&dir).unwrap();
    let out = std::process::Command::new("sh").args(["-c", &shell_line(dir.to_str().unwrap(), &s(&["pwd", "-P"]))]).output().unwrap();
    assert_eq!(std::path::Path::new(String::from_utf8_lossy(&out.stdout).trim()), dir.canonicalize().unwrap());
    // A folder literally named "-" (`cd -` and even `cd -- -` mean the previous folder), and one
    // that looks like an option.
    assert_eq!(shell_line("-", &s(&["pwd"])), "cd -- ./- && pwd");
    assert_eq!(shell_line("-P", &s(&["pwd"])), "cd -- -P && pwd");
    std::fs::create_dir_all(dir.join("-")).unwrap();
    let out = std::process::Command::new("sh").args(["-c", &shell_line("-", &s(&["pwd", "-P"]))]).current_dir(&dir).output().unwrap();
    assert_eq!(std::path::Path::new(String::from_utf8_lossy(&out.stdout).trim()), dir.canonicalize().unwrap().join("-"));
}

#[test]
fn says_where_a_process_is() {
    let me = std::process::id() as i32;
    assert!(whereabouts(me).starts_with(&format!("pid {me}")));
    assert_eq!(whereabouts(9_999_999), "pid 9999999", "no such process: just the pid");
}
