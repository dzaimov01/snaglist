use snaglist::seal::{Seal, collect};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Folder(PathBuf);

impl Folder {
    fn new(files: &[(&str, &str)]) -> Folder {
        let root = std::env::temp_dir().join(format!(
            "snaglist-seal-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&root).unwrap();
        let folder = Folder(root.canonicalize().unwrap());
        for (name, body) in files {
            folder.write(name, body);
        }
        folder
    }

    fn write(&self, name: &str, body: &str) {
        let path = self.0.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn seal(&self) -> Seal {
        let files = collect(std::slice::from_ref(&self.0)).unwrap();
        Seal::of(&files, &self.0).unwrap()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn collect_finds_snag_files_all_the_way_down_in_order() {
    let folder = Folder::new(&[
        ("b.snag", ""),
        ("a.snag", ""),
        ("deep/er/c.snag", ""),
        ("notes.txt", ""),
    ]);
    let found = collect(&[folder.path().to_path_buf()]).unwrap();
    let names: Vec<String> = found
        .iter()
        .map(|p| {
            p.strip_prefix(folder.path())
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(names, vec!["a.snag", "b.snag", "deep/er/c.snag"]);
}

#[test]
fn collect_takes_a_named_file_as_it_is_and_lists_it_once() {
    let folder = Folder::new(&[("a.snag", ""), ("b.snag", "")]);
    let a = folder.path().join("a.snag");
    let found = collect(&[a.clone(), folder.path().to_path_buf(), a.clone()][..]).unwrap();
    assert_eq!(found.len(), 2);
    assert_eq!(found[0], a);
}

#[test]
fn collect_says_which_path_is_missing() {
    let problem = collect(&[PathBuf::from("/no/such/checks")]).unwrap_err();
    assert!(problem.contains("/no/such/checks"), "{problem}");
}

#[test]
fn paths_in_a_seal_are_relative_to_the_lock_folder() {
    let folder = Folder::new(&[("checks/a.snag", "one")]);
    let seal = folder.seal();
    assert_eq!(seal.entries.len(), 1);
    assert_eq!(seal.entries[0].path, "checks/a.snag");
    // SHA-256 of "one".
    assert_eq!(
        seal.entries[0].sha256,
        "7692c3ad3540bb803c020b3aee66cd8887123234ea0c6e7143c0add73ff431ed"
    );
}

#[test]
fn the_fingerprint_changes_with_any_change_to_the_checks() {
    let folder = Folder::new(&[("a.snag", "one"), ("b.snag", "two")]);
    let before = folder.seal().fingerprint();
    assert_eq!(before, folder.seal().fingerprint());
    assert_eq!(before.len(), 64);

    folder.write("a.snag", "one!");
    let edited = folder.seal().fingerprint();
    assert_ne!(before, edited);

    folder.write("c.snag", "three");
    assert_ne!(edited, folder.seal().fingerprint());
}

#[test]
fn a_seal_survives_being_written_and_read_back() {
    let folder = Folder::new(&[("a.snag", "one"), ("deep/b.snag", "two")]);
    let seal = folder.seal();
    let read_back = Seal::from_json(&seal.to_json()).unwrap();
    assert_eq!(seal, read_back);
    assert_eq!(seal.fingerprint(), read_back.fingerprint());
}

#[test]
fn a_lock_file_that_is_not_a_seal_is_rejected() {
    assert!(Seal::from_json("not json").is_err());
    assert!(Seal::from_json("{\"files\": 3}").is_err());
}

#[test]
fn unchanged_checks_have_no_problems() {
    let folder = Folder::new(&[("a.snag", "one"), ("b.snag", "two")]);
    assert_eq!(
        folder.seal().problems(&folder.seal(), folder.path()),
        Vec::<String>::new()
    );
}

#[test]
fn an_edited_check_is_reported() {
    let folder = Folder::new(&[("a.snag", "one"), ("b.snag", "two")]);
    let sealed = folder.seal();
    folder.write("b.snag", "two, but weaker");
    let problems = sealed.problems(&folder.seal(), folder.path());
    assert_eq!(
        problems,
        vec!["b.snag changed after it was sealed".to_string()]
    );
}

#[test]
fn a_check_added_after_sealing_is_reported() {
    let folder = Folder::new(&[("a.snag", "one")]);
    let sealed = folder.seal();
    folder.write("new.snag", "extra");
    let problems = sealed.problems(&folder.seal(), folder.path());
    assert_eq!(
        problems,
        vec!["new.snag is not covered by the seal".to_string()]
    );
}

#[test]
fn a_sealed_check_that_was_deleted_is_reported() {
    let folder = Folder::new(&[("a.snag", "one"), ("b.snag", "two")]);
    let sealed = folder.seal();
    std::fs::remove_file(folder.path().join("b.snag")).unwrap();
    let problems = sealed.problems(&folder.seal(), folder.path());
    assert_eq!(
        problems,
        vec!["b.snag was sealed but is now missing".to_string()]
    );
}

#[test]
fn running_only_some_of_the_sealed_checks_is_not_a_problem() {
    let folder = Folder::new(&[("a.snag", "one"), ("b.snag", "two")]);
    let sealed = folder.seal();
    let only_a = Seal::of(&[folder.path().join("a.snag")], folder.path()).unwrap();
    assert_eq!(
        sealed.problems(&only_a, folder.path()),
        Vec::<String>::new()
    );
}

#[test]
fn a_file_outside_the_lock_folder_is_named_by_a_relative_path() {
    let folder = Folder::new(&[("checks/a.snag", "one"), ("project/keep.txt", "")]);
    let seal = Seal::of(
        &[folder.path().join("checks/a.snag")],
        &folder.path().join("project"),
    )
    .unwrap();
    assert_eq!(seal.entries[0].path, "../checks/a.snag");
}

#[test]
fn the_fingerprint_does_not_depend_on_where_the_folders_sit() {
    let make = || Folder::new(&[("checks/a.snag", "one"), ("project/keep.txt", "")]);
    let (here, there) = (make(), make());
    let print = |folder: &Folder| {
        Seal::of(
            &[folder.path().join("checks/a.snag")],
            &folder.path().join("project"),
        )
        .unwrap()
        .fingerprint()
    };
    assert_eq!(print(&here), print(&there));
}

#[test]
fn a_deleted_file_outside_the_lock_folder_is_still_noticed() {
    let folder = Folder::new(&[
        ("checks/a.snag", "one"),
        ("checks/b.snag", "two"),
        ("project/keep.txt", ""),
    ]);
    let lock_folder = folder.path().join("project");
    let both = [
        folder.path().join("checks/a.snag"),
        folder.path().join("checks/b.snag"),
    ];
    let sealed = Seal::of(&both, &lock_folder).unwrap();
    std::fs::remove_file(&both[1]).unwrap();
    let now = Seal::of(&both[..1], &lock_folder).unwrap();
    assert_eq!(
        sealed.problems(&now, &lock_folder),
        vec!["../checks/b.snag was sealed but is now missing".to_string()]
    );
}
