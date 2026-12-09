use std::process::Command;

#[test]
fn m0_headless_demo_runs_and_preserves_rebase() {
    let exe = env!("CARGO_BIN_EXE_trit-headless");
    let output = Command::new(exe)
        .output()
        .expect("trit-headless should execute");
    assert!(
        output.status.success(),
        "trit-headless failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8(output.stdout).expect("stdout must be UTF-8");
    for needle in [
        "M0 OK",
        "preserved=true",
        "zone=zone:6 name=ship.cabin",
        "render relative",
        "seconds=0.050000",
    ] {
        assert!(
            stdout.contains(needle),
            "demo output is missing {needle:?}:\n{stdout}"
        );
    }
}
