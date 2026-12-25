#![cfg(target_os = "linux")]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}")).expect("written");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("executable");
}

#[test]
fn installing_to_a_relative_directory_leaves_the_binary_there() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (release, tools, home) = (
        dir.path().join("release"),
        dir.path().join("tools"),
        dir.path().join("home"),
    );
    for made in [&release, &tools, &home] {
        std::fs::create_dir(made).expect("made");
    }
    script(&release.join("shelfmpv"), "echo installed\n");
    let target = match std::env::consts::ARCH {
        "x86_64" => "x86_64-unknown-linux-musl",
        "aarch64" => "aarch64-unknown-linux-musl",
        _ => return,
    };
    let packed = Command::new("sh")
        .arg("-c")
        .arg(format!(
            "tar -czf shelfmpv-{target}.tar.gz shelfmpv && sha256sum *.tar.gz >SHA256SUMS"
        ))
        .current_dir(&release)
        .status()
        .expect("packed");
    assert!(packed.success());
    // Asked once for the newest tag, then for the files.
    script(
        &tools.join("curl"),
        &format!(
            "case \"$*\" in\n*-w*) echo https://host/tag/v1 ;;\n*) cp '{}'/* . ;;\nesac\n",
            release.display()
        ),
    );
    script(&tools.join("mpv"), "");

    let path = std::env::var("PATH").expect("a PATH");
    let installed = Command::new("sh")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("install.sh"))
        .current_dir(&home)
        .env("PATH", format!("{}:{path}", tools.display()))
        .env("SHELFMPV_INSTALL_DIR", "my bin")
        .output()
        .expect("sh runs");
    let said = String::from_utf8_lossy(&installed.stderr);
    assert!(installed.status.success(), "{said}");

    let ran = Command::new(home.join("my bin/shelfmpv")).output();
    assert_eq!(ran.expect("it is there").stdout, b"installed\n");
}
