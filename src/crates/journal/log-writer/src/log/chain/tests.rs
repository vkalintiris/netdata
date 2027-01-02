// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use std::fs;

#[test]
fn retention_counts_and_deletes_disposed_files_first() {
    let tmp = tempfile::tempdir().expect("create temp dir");
    let machine_id = Uuid::new_v4();
    let path = tmp.path().join(machine_id.to_string());
    fs::create_dir(&path).expect("create machine-id dir");
    let archived = create_chain_file(&path, "system", machine_id, 1, 1).expect("chain file");
    fs::write(archived.path(), b"journal").expect("write archive");
    let stamp = 1_700_000_000_000_000_u64;
    let chain_name = format!(
        "system@{:032x}-{:016x}-{:016x}@{stamp:016x}-{:016x}.journal~",
        1, 1, 1, 2
    );
    let strict_name = format!("system@{stamp:016x}-{:016x}.journal~", 1);
    let foreign = format!("other@{stamp:016x}-{:016x}.journal~", 1);
    for name in [&chain_name, &strict_name, &foreign] {
        fs::write(path.join(name), b"x").expect("write disposed");
    }

    let mut chain =
        OwnedChain::new(path.clone(), machine_id, Source::System).expect("create chain");
    assert_eq!(chain.inner.len(), 3, "foreign source is not counted");
    assert!(
        chain
            .delete_oldest_file(None)
            .expect("delete")
            .unwrap()
            .is_disposed()
    );
    assert!(
        chain
            .delete_oldest_file(None)
            .expect("delete")
            .unwrap()
            .is_disposed()
    );
    assert!(!path.join(&chain_name).exists());
    assert!(!path.join(&strict_name).exists());
    assert!(path.join(&foreign).exists());
    assert!(Path::new(archived.path()).exists());
}

#[test]
fn delete_oldest_file_preserves_accounting_on_remove_error() {
    let tmp = tempfile::tempdir().expect("create temp dir");
    let machine_id = Uuid::new_v4();
    let path = tmp.path().join(machine_id.to_string());
    fs::create_dir(&path).expect("create machine-id dir");

    let mut chain =
        OwnedChain::new(path.clone(), machine_id, Source::System).expect("create chain");
    let file = create_chain_file(&path, "system", machine_id, 1, 1).expect("create chain file");
    fs::write(file.path(), b"journal").expect("write journal file");

    let file_size = fs::metadata(file.path()).expect("stat journal file").len();
    chain.inner.insert_file(file.clone());
    chain.file_sizes.insert(file.clone(), file_size);
    chain.total_size = file_size;

    // a directory in the place of the file: nobody can remove that as a file
    fs::remove_file(file.path()).expect("remove journal file");
    fs::create_dir(file.path()).expect("create directory at the journal path");

    let delete_result = chain.delete_oldest_file(None);

    match delete_result {
        Ok(Some(_)) => panic!("expected deletion to fail, but the oldest file was removed"),
        Ok(None) => panic!("expected the oldest file to be selected for deletion"),
        Err(err) => assert!(matches!(err, WriterError::Io(_))),
    }

    assert_eq!(chain.inner.len(), 1);
    assert_eq!(chain.file_sizes.get(&file), Some(&file_size));
    assert_eq!(chain.total_size, file_size);
}

#[test]
fn delete_files_older_than_reports_successes_and_preserves_failed_file() {
    let tmp = tempfile::tempdir().expect("create temp dir");
    let machine_id = Uuid::new_v4();
    let path = tmp.path().join(machine_id.to_string());
    fs::create_dir(&path).expect("create machine-id dir");

    let mut chain =
        OwnedChain::new(path.clone(), machine_id, Source::System).expect("create chain");
    let deletable_file =
        create_chain_file(&path, "system", machine_id, 1, 1).expect("create deletable chain file");
    let failed_file =
        create_chain_file(&path, "system", machine_id, 2, 2).expect("create failed chain file");

    fs::write(deletable_file.path(), b"journal").expect("write deletable journal file");
    fs::create_dir(failed_file.path()).expect("create directory at failed journal path");

    let deletable_size = fs::metadata(deletable_file.path())
        .expect("stat deletable journal file")
        .len();
    let failed_size = fs::metadata(failed_file.path())
        .expect("stat failed journal path")
        .len();
    chain.inner.insert_file(deletable_file.clone());
    chain.inner.insert_file(failed_file.clone());
    chain
        .file_sizes
        .insert(deletable_file.clone(), deletable_size);
    chain.file_sizes.insert(failed_file.clone(), failed_size);
    chain.total_size = deletable_size + failed_size;

    let retention = chain.delete_files_older_than(std::time::Duration::from_secs(1), None);

    assert_eq!(retention.deleted_files, vec![deletable_file.clone()]);
    match retention.error {
        Some(WriterError::Io(_)) => {}
        Some(err) => panic!("expected I/O error, got {err:?}"),
        None => panic!("expected deletion failure to be reported"),
    }

    assert_eq!(chain.inner.len(), 1);
    assert!(!chain.file_sizes.contains_key(&deletable_file));
    assert_eq!(chain.file_sizes.get(&failed_file), Some(&failed_size));
    assert_eq!(chain.total_size, failed_size);
    assert!(!PathBuf::from(deletable_file.path()).exists());
    assert!(PathBuf::from(failed_file.path()).is_dir());
}
