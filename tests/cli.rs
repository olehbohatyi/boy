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
        "boy: unknown command `x`, run `boy` for help\n"
    );
}
