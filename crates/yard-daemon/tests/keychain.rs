//! The share node store over a fake `security` (sharing spec §6): the store yardd uses for a
//! `security` other than the system's. Tests never touch a Keychain.

mod support;

use std::os::unix::fs::symlink;
use yard_daemon::share::keychain::{NodeStore, SecurityTool};

fn keychain() -> (tempfile::TempDir, SecurityTool) {
    let dir = tempfile::tempdir().unwrap();
    let security = dir.path().join("security");
    symlink(support::FAKE, &security).unwrap();
    (dir, SecurityTool { security })
}

#[test]
fn keychain_write_then_read_round_trips() {
    let (_dir, k) = keychain();
    k.write("blog", b"\x00blob\xff").unwrap();
    assert_eq!(k.read("blog").unwrap(), Some(b"\x00blob\xff".to_vec()));
    k.write("blog", b"newer").unwrap();
    assert_eq!(k.read("blog").unwrap(), Some(b"newer".to_vec()), "a write replaces the item");
    assert_eq!(k.read("shop").unwrap(), None, "one item per site");
}

#[test]
fn keychain_a_missing_item_reads_none() {
    let (_dir, k) = keychain();
    assert_eq!(k.read("blog").unwrap(), None);
}

#[test]
fn keychain_delete_is_quiet_when_nothing_is_there() {
    let (_dir, k) = keychain();
    k.delete("blog").unwrap();
    k.write("blog", b"x").unwrap();
    k.delete("blog").unwrap();
    assert_eq!(k.read("blog").unwrap(), None);
}

#[test]
fn keychain_the_blob_never_reaches_argv() {
    let (dir, k) = keychain();
    let blob = b"the node's private key";
    k.write("blog", blob).unwrap();
    let log = std::fs::read_to_string(dir.path().join("security.log")).unwrap();
    use base64::Engine;
    let encoded = base64::engine::general_purpose::STANDARD.encode(blob);
    assert!(!log.contains(&encoded) && !log.contains("-w "), "{log}");
    assert!(log.lines().any(|l| l == "-i"), "the write went through security -i: {log}");
}

#[test]
fn keychain_a_write_that_did_not_stick_is_an_error() {
    // security -i can exit 0 when a command inside it failed; the write is read back.
    let (dir, k) = keychain();
    std::fs::write(dir.path().join("fake-keychain-locked"), "").unwrap();
    let e = k.write("blog", b"x").unwrap_err();
    assert!(e.message.contains("Keychain"), "{}", e.message);
}

#[test]
fn keychain_refuses_a_name_that_is_not_a_site() {
    // The name is a word on security -i's command line; a space would split it.
    let (_dir, k) = keychain();
    assert!(k.write("a b -w x", b"x").is_err());
    assert!(k.read("a b").is_err());
}
