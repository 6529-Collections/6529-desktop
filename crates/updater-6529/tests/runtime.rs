//! Optional integration test with the pinned AppImage Type 2 runtime.
//! The test supplies two local fixtures. No product or service is started.
#![cfg(all(target_os = "linux", target_arch = "x86_64", feature = "appimage"))]
use std::fs::{self, File, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use updater_6529::{appimage, appimage::AppImage, measure, Artifact};

const RUNTIME_SHA: &str = "2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d";

fn build(runtime: &Path, dir: &Path, name: &str) -> (u64, String) {
    let root = dir.join("AppDir");
    fs::create_dir_all(root.join("usr/bin")).unwrap();
    fs::write(root.join("version"), name).unwrap();
    fs::copy(std::env::current_exe().unwrap(), root.join("usr/bin/probe")).unwrap();
    fs::write(
        root.join("AppRun"),
        "#!/bin/sh\nexec \"$APPDIR/usr/bin/probe\" --exact inside --ignored --nocapture\n",
    )
    .unwrap();
    fs::set_permissions(root.join("AppRun"), Permissions::from_mode(0o700)).unwrap();
    let payload = format!("{name}.squashfs");
    assert!(Command::new("mksquashfs")
        .current_dir(dir)
        .args([
            "AppDir",
            &payload,
            "-processors",
            "1",
            "-quiet",
            "-noappend",
            "-no-progress"
        ])
        .status()
        .unwrap()
        .success());
    let mut output = File::create(dir.join(name)).unwrap();
    std::io::copy(&mut File::open(runtime).unwrap(), &mut output).unwrap();
    std::io::copy(&mut File::open(dir.join(payload)).unwrap(), &mut output).unwrap();
    drop(output);
    fs::set_permissions(dir.join(name), Permissions::from_mode(0o700)).unwrap();
    measure(File::open(dir.join(name)).unwrap()).unwrap()
}

#[test]
#[ignore = "runs inside the two AppImages created by round_trip"]
fn inside() {
    let path = appimage::running(Path::new("usr/bin/probe")).unwrap();
    let dir = std::env::current_dir().unwrap();
    assert_eq!(path, dir.join("Keep this name"));
    let root = std::env::var_os("APPDIR").unwrap();
    let version = fs::read_to_string(Path::new(&root).join("version")).unwrap();
    let action = std::env::var("TEST_ACTION").unwrap();
    assert_eq!(version, if action == "restore" { "new" } else { "old" });
    let (old_size, old_sha) = measure(File::open(dir.join("old")).unwrap()).unwrap();
    let (new_size, new_sha) = measure(File::open(dir.join("new")).unwrap()).unwrap();
    let old = Artifact {
        size: old_size,
        sha256: &old_sha,
    };
    let new = Artifact {
        size: new_size,
        sha256: &new_sha,
    };
    let app = AppImage::open(&path).unwrap();
    match action.as_str() {
        "install" => app.install(&dir.join("new"), old, new).unwrap(),
        "restore" => app.restore(new, old).unwrap(),
        "confirm" => app.confirm(old, new).unwrap(),
        _ => unreachable!(),
    }
    fs::write(dir.join(action), version).unwrap();
}

#[test]
#[ignore = "requires APPIMAGE_RUNTIME, mksquashfs and an unprivileged Linux user"]
fn round_trip() {
    let runtime = std::env::var_os("APPIMAGE_RUNTIME").unwrap();
    assert_eq!(
        measure(File::open(&runtime).unwrap()).unwrap().1,
        RUNTIME_SHA
    );
    let dir = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("updater-mount-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();
    let old = build(runtime.as_ref(), &dir, "old");
    let new = build(runtime.as_ref(), &dir, "new");
    let path = dir.join("Keep this name");
    fs::copy(dir.join("old"), &path).unwrap();
    for (action, expected) in [("install", &new), ("restore", &old), ("confirm", &old)] {
        let status = Command::new(&path)
            .current_dir(&dir)
            .env("TEST_ACTION", action)
            .status()
            .unwrap();
        assert!(status.success());
        assert!(dir.join(action).exists());
        assert_eq!(&measure(File::open(&path).unwrap()).unwrap(), expected);
    }
    fs::remove_dir_all(dir).unwrap();
}
