use serde_json::{json, Value};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn run(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_wocli"))
        .current_dir(root)
        .args(args)
        .env("WOCLI_HOME", root.join("private-library"))
        .env("WOCLI_RUNTIME_DIR", root.join("private-run"))
        .env("WOCLI_DOWNLOAD_DIR", root.join("private-downloads"))
        .env("WOCLI_AUDIO_OUTPUT", "null")
        .env("HTTP_PROXY", "http://demo:dummy@http.invalid:8080")
        .env("HTTPS_PROXY", "http://demo:dummy@https.invalid:8080")
        .env("ALL_PROXY", "http://demo:dummy@all.invalid:8080")
        .env("NO_PROXY", "private.internal,127.0.0.1")
        .output()
        .unwrap()
}

fn cli(root: &Path, args: &[&str]) -> Value {
    let mut args = args.to_vec();
    args.push("--json");
    let result = run(root, &args);
    assert!(result.status.success(), "{args:?}");
    serde_json::from_slice(&result.stdout).unwrap()
}

#[test]
fn unsupported_previews_fail_before_opening_storage() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for args in [
        &["playlist", "delete", "A", "--dry-run"][..],
        &["--dry-run", "playlist", "drop", "A", "--entry", "1"],
        &[
            "playlist",
            "match",
            "A",
            "--dry-run",
            "--entry",
            "1",
            "--id",
            "local:1",
        ],
        &["playlist", "restore", "A", "--id", "1", "--dry-run"],
        &[
            "playlist",
            "export",
            "A",
            "--output",
            "list.json",
            "--force",
            "--dry-run",
        ],
        &["playlist", "import", "list.csv", "--name", "--dry-run"],
        &["config", "volume", "1", "--dry-run"],
        &["queue", "clear", "--dry-run"],
    ] {
        let mut with_json = args.to_vec();
        with_json.push("--json");
        let result = run(root, &with_json);
        assert!(!result.status.success(), "{args:?}");
        assert!(result.stdout.is_empty());
        let error: Value = serde_json::from_slice(&result.stderr).unwrap();
        assert_eq!(error["ok"], false);
        assert_eq!(error["code"], "invalid_arguments");
        assert!(error["error"].as_str().unwrap().contains("--dry-run"));
        assert_eq!(fs::read_dir(root).unwrap().count(), 0);
    }
}

#[test]
fn previews_keep_playlist_members_backups_and_output_intact() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("song.wav"), b"offline fixture").unwrap();
    fs::write(
        root.join("list.csv"),
        "title,artist,path\nfirst,artist,song.wav\nsecond,artist,missing.wav\n",
    )
    .unwrap();
    fs::write(root.join("export.json"), b"keep").unwrap();
    let import = ["playlist", "import", "list.csv", "--name", "A", "--offline"];
    let report = cli(root, &import);
    assert_eq!(report["summary"]["matched"], 1);
    let snapshot = || {
        json!({
            "lists": cli(root, &["playlist","list"]),
            "contents": cli(root, &["playlist","inspect","A"]),
            "members": cli(root, &["playlist","show","A"]),
            "backups": cli(root, &["playlist","backups","A"]),
        })
    };
    let before = snapshot();
    for args in [
        &["playlist", "resolve", "A", "--offline", "--dry-run"][..],
        &[
            "playlist",
            "import",
            "list.csv",
            "--name",
            "A",
            "--offline",
            "--dry-run",
            "--on-conflict",
            "replace",
        ],
    ] {
        let preview = cli(root, args);
        assert_eq!(preview["dry_run"], true);
        assert_eq!(preview["summary"]["total"], 2);
    }
    for args in [
        &["playlist", "drop", "A", "--entry", "1", "--dry-run"][..],
        &["playlist", "delete", "A", "--dry-run"],
        &[
            "playlist",
            "export",
            "A",
            "--output",
            "export.json",
            "--force",
            "--dry-run",
        ],
    ] {
        let result = run(root, args);
        assert!(!result.status.success());
        assert!(result.stdout.is_empty());
        assert!(String::from_utf8_lossy(&result.stderr).contains("--dry-run"));
    }
    assert_eq!(snapshot(), before);
    assert_eq!(fs::read(root.join("export.json")).unwrap(), b"keep");
}

#[test]
fn doctor_never_prints_proxy_values_and_share_hides_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for share in [false, true] {
        for json in [false, true] {
            let mut args = vec!["doctor"];
            if share {
                args.push("--share");
            }
            if json {
                args.push("--json");
            }
            let result = run(root, &args);
            assert!(result.status.success());
            let report: Value = serde_json::from_slice(&result.stdout).unwrap();
            for stream in [&result.stdout, &result.stderr] {
                let text = String::from_utf8_lossy(stream);
                for hidden in ["demo", "dummy", ".invalid", "private.internal", "127.0.0.1"] {
                    assert!(!text.contains(hidden));
                }
                if share {
                    for hidden in ["private-library", "private-run", "private-downloads"] {
                        assert!(!text.contains(hidden));
                    }
                }
            }
            for key in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"] {
                assert_eq!(report["env"][key], true);
            }
            for key in ["home", "runtime_dir", "socket"] {
                assert_eq!(report[key].is_null(), share);
            }
            assert_eq!(report["service_running"], false);
        }
    }
}

#[test]
fn doctor_is_available_with_broken_settings_and_unreadable_library() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let home = root.join("private-library");
    fs::create_dir_all(home.join("library.sqlite3")).unwrap();
    let settings = home.join("settings.json");
    fs::write(&settings, b"{invalid settings").unwrap();
    let report = cli(root, &["doctor", "--share"]);
    assert_eq!(report["settings_valid"], false);
    assert_eq!(report["service_running"], false);
    assert_eq!(fs::read(settings).unwrap(), b"{invalid settings");
    assert!(!run(root, &["config", "tray", "true", "--share"])
        .status
        .success());
}
