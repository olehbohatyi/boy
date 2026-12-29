use std::process::Command;

fn boy(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_boy"))
        .args(args)
        .output()
        .expect("failed to run boy")
}

#[test]
fn no_arguments_prints_the_five_commands() {
    let out = boy(&[]);
    assert!(out.status.success());

    let text = String::from_utf8(out.stdout).unwrap();
    for cmd in [
        "boy i [name]",
        "boy r [name]",
        "boy l ",
        "boy s [name]",
        "boy u [name]",
    ] {
        assert!(text.contains(cmd), "missing `{cmd}` in:\n{text}");
    }
}

#[test]
fn unknown_command_fails_and_points_to_the_help() {
    let out = boy(&["x"]);
    assert_eq!(out.status.code(), Some(2));
    // Not a terminal, so no colour.
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        "unknown command x\nrun boy to see help\n"
    );
}

#[test]
fn a_missing_or_an_extra_word_is_said_with_the_right_form() {
    for (args, said) in [
        (&["r"][..], "the name is missing\nboy r [name] remove\n"),
        (&["l", "x"], "too many words here\nboy l for full list\n"),
        (
            &["s", "a", "b"],
            "too many words here\nboy s [name] search\n",
        ),
    ] {
        let out = boy(args);
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(String::from_utf8(out.stderr).unwrap(), said);
    }
}

/// A second boy waits for the first one, and Ctrl+C ends it while it waits.
#[test]
fn one_boy_at_a_time_and_ctrl_c_ends_the_wait() {
    use std::io::{BufRead, BufReader, Read};
    use std::process::Stdio;

    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir(home.path().join("temp")).unwrap();
    let left = home.path().join("temp/zed-1.0.part");
    std::fs::write(&left, "half").unwrap();
    // The test is the first boy.
    let first = std::fs::File::open(home.path()).unwrap();
    first.lock().unwrap();
    let start = || {
        let mut child = Command::new(env!("CARGO_BIN_EXE_boy"))
            .args(["r", "zed"])
            .env("BOY_HOME", home.path())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut said = BufReader::new(child.stderr.take().unwrap());
        let mut line = String::new();
        said.read_line(&mut line).unwrap();
        assert_eq!(line, "another boy is busy\n");
        (child, said)
    };
    let rest = |mut said: BufReader<std::process::ChildStderr>| {
        let mut text = String::new();
        said.read_to_string(&mut text).unwrap();
        text
    };

    let (mut child, said) = start();
    let kill = Command::new("/bin/kill")
        .args(["-INT", &child.id().to_string()])
        .status();
    assert!(kill.unwrap().success());
    assert_eq!(rest(said), "stopped by the user\n");
    assert_eq!(child.wait().unwrap().code(), Some(130));
    assert!(left.exists(), "the home was not its own to sweep");

    let (mut child, said) = start();
    drop(first);
    assert_eq!(rest(said), "zed is not inserted\nboy l to see others\n");
    assert_eq!(child.wait().unwrap().code(), Some(1));
    assert!(!left.exists(), "left by a boy that was killed");
}

/// With nobody to ask, the traces stay and the user is told what to do with them.
#[test]
fn traces_stay_when_there_is_nobody_to_ask() {
    let user = tempfile::tempdir().unwrap();
    let home = user.path().join(".boy");
    let trace = user.path().join(".cache/x");
    for dir in [&home.join("defs"), &home.join("pkgs/x/1.0"), &trace] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(trace.join("f"), "abc").unwrap();
    std::fs::write(
        home.join("lock.toml"),
        "[x]\nvers = \"1.0\"\nfile = \"x\"\nbins = []\n",
    )
    .unwrap();
    std::fs::write(
        home.join("defs/x.toml"),
        "[main]\nname = \"x\"\ninfo = \"x\"\nrepo = \"a/b\"\nbins = [\"x\"]\n\
         [data]\ndirs = [\"~/.cache/x\"]\n\
         [plat]\nmacos-amd64 = { file = \"x\", path = \"x\" }\n",
    )
    .unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_boy"))
        .args(["r", "x"])
        .env("HOME", user.path())
        .env("BOY_HOME", &home)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();

    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        "\nthese are left over\n~/.cache/x (3 B)\nnobody to ask, kept\nclear them yourself\n"
    );
    assert!(out.status.success());
    assert!(trace.join("f").exists());
}
