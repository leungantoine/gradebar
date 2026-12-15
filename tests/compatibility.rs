use std::{fs, path::Path, process::Command};
use tempfile::tempdir;

fn run(root: &Path, command: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_gradebar"))
        .arg(command)
        .env("XDG_DATA_HOME", root)
        .output()
        .unwrap()
}

#[test]
fn displays_a_python_cache_without_resigning_in() {
    let temporary = tempdir().unwrap();
    let store = temporary.path().join("gradebar");
    fs::create_dir(&store).unwrap();
    fs::write(store.join("state.json"), r#"{
        "profile":"fixture", "method":"Portal", "status":"ready", "updated":"2026-12-12T17:03:41-08:00",
        "selected_period":{"id":"portal:g/s1","name":"Fall","source":"Portal","context":"P3/S1"},
        "gradebook":{
            "period":"P3","period_id":"portal:g/p3",
            "periods":[{"id":"portal:g/s1","name":"Fall","source":"Portal","context":"P3/S1"}],
            "courses":[{"title":"Active course","letter":"B","percent":88}]
        },
        "period_books":{
            "portal:g/s1":{"updated":"2026-12-10T14:21:05-08:00","book":{
                "period":"Fall","period_id":"portal:g/s1",
                "courses":[{"title":"Science & Lab","teacher":"Teacher","letter":"A","percent":96.5,
                    "class_distribution":[{"mark":"A","count":66},{"mark":"B","share":32}]}]
            }}
        }
    }"#).unwrap();
    let show = run(temporary.path(), "show");
    assert!(show.status.success());
    assert_eq!(
        String::from_utf8(show.stdout).unwrap(),
        "S1\n    A 96.5%  Science & Lab\nUpdated Dec 10, 14:21\n"
    );
    let bar = run(temporary.path(), "bar");
    assert!(bar.status.success());
    let line: serde_json::Value = serde_json::from_slice(&bar.stdout).unwrap();
    assert_eq!(line["class"], "ready");
    assert_eq!(
        line["tooltip"],
        "S1\nScience &amp; Lab  A 96.5%\nUpdated Dec 10, 14:21"
    );
}

#[test]
fn disabled_automatic_refresh_does_not_open_the_account() {
    let temporary = tempdir().unwrap();
    let store = temporary.path().join("gradebar");
    fs::create_dir(&store).unwrap();
    fs::write(store.join("preferences.json"), r#"{"auto_refresh":false}"#).unwrap();
    fs::write(store.join("state.json"), "deliberately invalid cache").unwrap();
    let auto = run(temporary.path(), "auto-sync");
    assert!(auto.status.success());
    assert!(auto.stdout.is_empty());
    assert!(auto.stderr.is_empty());
}
