use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use crate::id::{self, IdKind, SessionId};
use crate::sessions::progress::{MIGRATION, MigrationEvent};
use crate::{StateDir, StorageError, sync_parent_dir_durable};

use super::{
    ITEM, Json, Kind, PENDING_KEY, RUN, Rule, SESSION, SessionError, TASK, history, json, output,
    path, paths, rewrite_json, rewrite_table, table,
};

const FILE_LIMIT: u64 = 128 * 1024 * 1024;
const DISK_PHASE: &str = "Migrating id-named files";
const FILE_FIELD: &str = "prefixed id files";
const COLLISION: &str = "both legacy and prefixed paths exist; neither was overwritten";
const LINK_REFUSED: &str = "refusing to migrate an id path through a symbolic link";
const FILE_TOO_LARGE: &str = "id metadata exceeds the migration size limit";
const CHANGE_FIELDS: &[Rule] = &[
    ("holders/*", SESSION),
    ("holder", SESSION),
    ("request/holder", SESSION),
    ("client/session_id", SESSION),
    ("client/at", ITEM),
    ("request/client/session_id", SESSION),
    ("request/client/at", ITEM),
];

pub(in super::super) fn finish(
    connection: &Connection,
    state: &StateDir,
) -> Result<(), SessionError> {
    if !super::pending(connection)? {
        return Ok(());
    }
    MIGRATION.report(MigrationEvent::Phase { label: DISK_PHASE });
    let root = state.path();
    rename_children(&root.join("sessions"), &SESSION, "")?;
    let archives = root.join("sessions/archive");
    rename_children(&archives, &SESSION, "")?;
    for directory in directories(&archives)? {
        for file in entries(&directory)? {
            if file
                .extension()
                .is_some_and(|extension| extension == "jsonl")
            {
                rewrite_archive(&file)?;
            }
        }
    }
    let scratch = root.join("workflow-scratch");
    rename_children(&scratch, &SESSION, "")?;
    for directory in directories(&scratch)? {
        rename_children(&directory, &RUN, "")?;
    }
    migrate_plans(connection, root)?;
    migrate_integrations(root)?;
    migrate_changes(root)?;
    rewrite_file(&root.join("sandboxes/instances.json"), |value| {
        paths(
            value,
            &[
                ("records/*/id", Kind::Uuid(id::Sandbox::PREFIX)),
                (
                    "records/*/workcell_binding/sandbox_record",
                    Kind::Uuid(id::Sandbox::PREFIX),
                ),
            ],
        )
    })?;
    migrate_remote_journal(root)?;
    // Lease names are transient lock identities, not data. Never move or unlink a possibly
    // locked inode: the lease catalog removes inactive files, and migration excludes live leases.
    connection.execute(
        "DELETE FROM state WHERE scope = 'global' AND key = ?1",
        [PENDING_KEY],
    )?;
    Ok(())
}

fn entries(directory: &Path) -> Result<Vec<PathBuf>, SessionError> {
    check_ancestors(directory)?;
    match fs::symlink_metadata(directory) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(StorageError::from(error).into()),
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(refused(directory, LINK_REFUSED));
        }
        Ok(metadata) if !metadata.is_dir() => return Ok(Vec::new()),
        Ok(_) => {}
    }
    fs::read_dir(directory)
        .map_err(StorageError::from)?
        .map(|entry| Ok(entry.map_err(StorageError::from)?.path()))
        .collect()
}

fn directories(directory: &Path) -> Result<Vec<PathBuf>, SessionError> {
    entries(directory)?
        .into_iter()
        .filter_map(|path| match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_dir() => Some(Ok(path)),
            Ok(_) => None,
            Err(error) => Some(Err(StorageError::from(error).into())),
        })
        .collect()
}

fn rename_children(directory: &Path, kind: &Kind, suffix: &str) -> Result<(), SessionError> {
    for source in entries(directory)? {
        let Some(name) = source.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some(body) = name.strip_suffix(suffix) else {
            continue;
        };
        if let Some(new) = kind.rewrite(body) {
            rename(&source, &directory.join(format!("{new}{suffix}")))?;
        }
    }
    Ok(())
}

fn rename(source: &Path, destination: &Path) -> Result<(), SessionError> {
    check_ancestors(source)?;
    check_ancestors(destination)?;
    let metadata = match fs::symlink_metadata(source) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(StorageError::from(error).into()),
    };
    if metadata.file_type().is_symlink() {
        return Err(refused(source, LINK_REFUSED));
    }
    match fs::symlink_metadata(destination) {
        Ok(_) => return Err(refused(destination, COLLISION)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(StorageError::from(error).into()),
    }
    fs::rename(source, destination).map_err(StorageError::from)?;
    sync_parent_dir_durable(destination)?;
    Ok(())
}

fn check_ancestors(path: &Path) -> Result<(), SessionError> {
    for ancestor in path.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(refused(ancestor, LINK_REFUSED));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(StorageError::from(error).into()),
        }
    }
    Ok(())
}

fn refused(path: &Path, reason: &str) -> SessionError {
    SessionError::CorruptDatabaseValue {
        field: FILE_FIELD,
        reason: format!("{}: {reason}", path.display()),
    }
}

fn digest(value: &str) -> String {
    Sha256::digest(value.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn migrate_plans(connection: &Connection, root: &Path) -> Result<(), SessionError> {
    for project in directories(&root.join("projects"))? {
        let directory = project.join("plans/sessions");
        if !directory.try_exists().map_err(StorageError::from)? {
            continue;
        }
        // The hash cannot be reversed. Live and tombstoned sessions supply the old spellings;
        // aliases in the same project are visited independently, without touching plan names.
        let mut select = connection
            .prepare("SELECT id FROM sessions UNION SELECT session_id FROM session_tombstones")?;
        let mut rows = select.query([])?;
        while let Some(row) = rows.next()? {
            let bytes: Vec<u8> = row.get(0)?;
            let Ok(bytes) = bytes.try_into() else {
                continue;
            };
            let id = SessionId::from_bytes(bytes);
            let destination = directory.join(format!("session-{}", digest(&id.to_string())));
            for old in [id.legacy_base58(), id.body()] {
                let source = directory.join(format!("session-{}", digest(&old)));
                rename(&source, &destination)?;
            }
        }
    }
    Ok(())
}

fn migrate_integrations(root: &Path) -> Result<(), SessionError> {
    let integrations = root.join("integrations");
    rename_children(
        &integrations.join("secrets"),
        &Kind::Uuid(id::Connection::PREFIX),
        "",
    )?;
    rename_children(
        &integrations.join("viewed"),
        &Kind::Uuid(id::Connection::PREFIX),
        ".json",
    )?;
    rewrite_file(&integrations.join("connections.json"), |value| {
        paths(
            value,
            &[("connections/*/id", Kind::Uuid(id::Connection::PREFIX))],
        )
    })?;
    Ok(())
}

fn migrate_changes(root: &Path) -> Result<(), SessionError> {
    for store in directories(&root.join("workspace-changes"))? {
        for name in ["records", "open", "reverts", "evicted"] {
            for file in entries(&store.join(name))? {
                if file.extension().is_none_or(|extension| extension != "json") {
                    continue;
                }
                let mut holder = None;
                rewrite_file(&file, |value| {
                    let changed = paths(value, CHANGE_FIELDS);
                    holder = value
                        .get("holder")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    changed
                })?;
                if name == "evicted"
                    && let Some(holder) = holder
                {
                    let destination = file.with_file_name(format!("{}.json", digest(&holder)));
                    if destination != file {
                        rename(&file, &destination)?;
                    }
                }
            }
        }
    }
    Ok(())
}

fn rewrite_file(
    file: &Path,
    mut rewrite: impl FnMut(&mut Value) -> bool,
) -> Result<(), SessionError> {
    check_ancestors(file)?;
    let metadata = match fs::symlink_metadata(file) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(StorageError::from(error).into()),
    };
    if metadata.file_type().is_symlink() {
        return Err(refused(file, LINK_REFUSED));
    }
    if metadata.len() > FILE_LIMIT {
        return Err(refused(file, FILE_TOO_LARGE));
    }
    let bytes = fs::read(file).map_err(StorageError::from)?;
    let mut value: Value = serde_json::from_slice(&bytes).map_err(StorageError::from)?;
    if rewrite(&mut value) {
        let mut temporary = NamedTempFile::new_in(file.parent().unwrap_or(Path::new(".")))
            .map_err(StorageError::from)?;
        serde_json::to_writer(&mut temporary, &value).map_err(StorageError::from)?;
        temporary
            .as_file()
            .set_permissions(metadata.permissions())
            .map_err(StorageError::from)?;
        publish(temporary, file)?;
    }
    Ok(())
}

fn publish(temporary: NamedTempFile, path: &Path) -> Result<(), SessionError> {
    temporary.as_file().sync_all().map_err(StorageError::from)?;
    temporary
        .persist(path)
        .map_err(|error| StorageError::from(error.error))?;
    sync_parent_dir_durable(path)?;
    Ok(())
}

fn rewrite_archive(file: &Path) -> Result<(), SessionError> {
    check_ancestors(file)?;
    let metadata = fs::symlink_metadata(file).map_err(StorageError::from)?;
    if metadata.file_type().is_symlink() {
        return Err(refused(file, LINK_REFUSED));
    }
    let mut input = BufReader::new(File::open(file).map_err(StorageError::from)?);
    let mut temporary = NamedTempFile::new_in(file.parent().unwrap_or(Path::new(".")))
        .map_err(StorageError::from)?;
    let mut line = String::new();
    let mut changed = false;
    loop {
        line.clear();
        let length = input
            .by_ref()
            .take(FILE_LIMIT + 1)
            .read_line(&mut line)
            .map_err(StorageError::from)?;
        if length == 0 {
            break;
        }
        if length as u64 > FILE_LIMIT {
            return Err(refused(file, FILE_TOO_LARGE));
        }
        let mut value: Value = serde_json::from_str(&line).map_err(StorageError::from)?;
        let rewritten = match value.get("t").and_then(Value::as_str) {
            Some("header") => path(&mut value, "id", &SESSION),
            Some("msg" | "sub_msg") => {
                let changed = path(&mut value, "sub", &TASK);
                value.get_mut("d").is_some_and(history) | changed
            }
            Some("out") => value.get_mut("d").is_some_and(output),
            Some("meta") => {
                rewrite_json(&mut value, &Json::Metadata, &[])
                    | paths(
                        &mut value,
                        &[
                            ("subagent_task_specs/#", TASK),
                            (
                                "workspace_binding/sandbox_record",
                                Kind::Uuid(id::Sandbox::PREFIX),
                            ),
                        ],
                    )
            }
            _ => false,
        };
        if rewritten {
            serde_json::to_writer(&mut temporary, &value).map_err(StorageError::from)?;
            temporary.write_all(b"\n").map_err(StorageError::from)?;
            changed = true;
        } else {
            temporary
                .write_all(line.as_bytes())
                .map_err(StorageError::from)?;
        }
    }
    if changed {
        temporary
            .as_file()
            .set_permissions(metadata.permissions())
            .map_err(StorageError::from)?;
        publish(temporary, file)?;
    }
    Ok(())
}

fn migrate_remote_journal(root: &Path) -> Result<(), SessionError> {
    let file = root.join("recovery/remote-operations.db");
    check_ancestors(&file)?;
    if !file.try_exists().map_err(StorageError::from)? {
        return Ok(());
    }
    let mut connection = Connection::open_with_flags(
        file,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    let transaction = connection.transaction()?;
    rewrite_table(
        &transaction,
        &table(
            "remote_operations",
            &["rowid"],
            vec![json(
                "binding",
                Json::Paths(&[("sandbox_record", Kind::Uuid(id::Sandbox::PREFIX))]),
            )],
        ),
    )?;
    transaction.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;

    use rusqlite::params;
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;

    use crate::StateDir;
    use crate::id::{self, IdKind, SessionId, canonical};
    use crate::sessions::{SessionDatabase, WORKFLOWS_DOWNGRADE};

    use super::super::{pending, rewrite_stored};
    use super::{COLLISION, PENDING_KEY, digest, finish, rename};

    const SECRET: &str = "private canary";
    const CONTENT: &str = "plan contents";
    const PLAN: &str = "plan.md";
    const RUN: &str = "quiet-river-otter";
    const KEPT: &str = "renaming ids must retain file contents";
    const RESUMED: &str = "the disk marker must survive a partial pass";
    const COMPLETE: &str = "the disk marker is removed only after every rename";

    #[test]
    fn disk_metadata_preserves_foreign_ids_and_prose() {
        let temporary = TempDir::new().unwrap();
        let state = StateDir::from_path(temporary.path().to_path_buf());
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let session = SessionId::generate();
        let old = session.legacy_base58();
        let changes = temporary.path().join("workspace-changes/store/evicted");
        fs::create_dir_all(&changes).unwrap();
        fs::write(
            changes.join(format!("{}.json", digest(&old))),
            json!({"holder":old,"client":{"session_id":old,"at":old},"text":old}).to_string(),
        )
        .unwrap();
        let sandboxes = temporary.path().join("sandboxes");
        fs::create_dir_all(&sandboxes).unwrap();
        fs::write(sandboxes.join("instances.json"), json!({"records":[{"id":old,"workcell_binding":{"sandbox_record":old,"workspace":old}}]}).to_string()).unwrap();
        let viewed = temporary.path().join("integrations/viewed");
        fs::create_dir_all(&viewed).unwrap();
        fs::write(viewed.join(format!("{old}.json")), CONTENT).unwrap();
        let connection = database.connection_mut();
        connection.execute_batch(WORKFLOWS_DOWNGRADE).unwrap();
        let transaction = connection.transaction().unwrap();
        rewrite_stored(&transaction).unwrap();
        transaction.commit().unwrap();
        finish(connection, &state).unwrap();
        let value: Value = serde_json::from_slice(
            &fs::read(changes.join(format!("{}.json", digest(&session.to_string())))).unwrap(),
        )
        .unwrap();
        assert_eq!(value["holder"], session.to_string(), "{KEPT}");
        assert_eq!(value["client"]["session_id"], session.to_string(), "{KEPT}");
        assert_eq!(
            value["client"]["at"],
            canonical(id::Item::PREFIX, &old).unwrap(),
            "{KEPT}"
        );
        assert_eq!(value["text"], old, "{KEPT}");
        let value: Value =
            serde_json::from_slice(&fs::read(sandboxes.join("instances.json")).unwrap()).unwrap();
        assert_eq!(
            value["records"][0]["id"],
            canonical(id::Sandbox::PREFIX, &old).unwrap(),
            "{KEPT}"
        );
        assert_eq!(
            value["records"][0]["workcell_binding"]["sandbox_record"],
            canonical(id::Sandbox::PREFIX, &old).unwrap(),
            "{KEPT}"
        );
        assert_eq!(
            value["records"][0]["workcell_binding"]["workspace"], old,
            "{KEPT}"
        );
        assert_eq!(
            fs::read_to_string(viewed.join(format!(
                "{}.json",
                canonical(id::Connection::PREFIX, &old).unwrap()
            )))
            .unwrap(),
            CONTENT,
            "{KEPT}"
        );
        assert!(!pending(connection).unwrap(), "{COMPLETE}");
    }

    #[test_case(false; "complete")]
    #[test_case(true; "resume_after_collision")]
    fn disk_renames_resume_without_overwriting(crash: bool) {
        let temporary = TempDir::new().unwrap();
        let state = StateDir::from_path(temporary.path().to_path_buf());
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let id = SessionId::generate();
        let old = id.legacy_base58();
        let connection = database.connection_mut();
        connection.execute_batch(WORKFLOWS_DOWNGRADE).unwrap();
        connection
            .execute(
                "INSERT INTO session_tombstones VALUES (?1, 1)",
                [id.as_bytes().as_slice()],
            )
            .unwrap();
        let session = temporary.path().join("sessions").join(&old);
        fs::create_dir_all(session.join("secrets")).unwrap();
        fs::write(session.join("secrets/key"), SECRET).unwrap();
        fs::create_dir_all(session.join("automations")).unwrap();
        fs::write(session.join("automations/notify.ts"), CONTENT).unwrap();
        let archive = temporary.path().join("sessions/archive").join(&old);
        fs::create_dir_all(&archive).unwrap();
        fs::write(
            archive.join("1.jsonl"),
            format!(
                "{}\n{}\n",
                json!({"t":"header", "id":old}),
                json!({"t":"msg", "d":{"id":old,"group_id":old,"text":old}})
            ),
        )
        .unwrap();
        let scratch = temporary
            .path()
            .join("workflow-scratch")
            .join(&old)
            .join(RUN);
        fs::create_dir_all(&scratch).unwrap();
        fs::write(scratch.join(PLAN), CONTENT).unwrap();
        let plans = temporary.path().join("projects/project/plans/sessions");
        let old_plan = plans.join(format!("session-{}", digest(&old)));
        fs::create_dir_all(&old_plan).unwrap();
        fs::write(old_plan.join(PLAN), CONTENT).unwrap();
        let integrations = temporary.path().join("integrations");
        fs::create_dir_all(integrations.join("secrets")).unwrap();
        fs::write(integrations.join("secrets").join(&old), SECRET).unwrap();
        fs::write(
            integrations.join("connections.json"),
            json!({"version":1,"connections":[{"id":old}]}).to_string(),
        )
        .unwrap();
        let destination = integrations
            .join("secrets")
            .join(canonical(id::Connection::PREFIX, &old).unwrap());
        if crash {
            fs::write(&destination, CONTENT).unwrap();
        }
        let transaction = connection.transaction().unwrap();
        rewrite_stored(&transaction).unwrap();
        transaction.commit().unwrap();
        if crash {
            let error = finish(connection, &state).unwrap_err();
            assert!(error.to_string().contains(COLLISION), "{RESUMED}");
            assert!(pending(connection).unwrap(), "{RESUMED}");
            assert_eq!(fs::read_to_string(&destination).unwrap(), CONTENT, "{KEPT}");
            assert!(!session.exists(), "{RESUMED}");
            fs::remove_file(&destination).unwrap();
        }
        drop(database);
        let mut database = SessionDatabase::open_state(&state).unwrap();
        let connection = database.connection_mut();
        assert!(!pending(connection).unwrap(), "{COMPLETE}");
        assert_eq!(
            fs::read_to_string(
                temporary
                    .path()
                    .join("sessions")
                    .join(id.to_string())
                    .join("secrets/key")
            )
            .unwrap(),
            SECRET,
            "{KEPT}"
        );
        assert_eq!(
            fs::read_to_string(
                temporary
                    .path()
                    .join("workflow-scratch")
                    .join(id.to_string())
                    .join(format!("run_{RUN}"))
                    .join(PLAN)
            )
            .unwrap(),
            CONTENT,
            "{KEPT}"
        );
        assert_eq!(
            fs::read_to_string(
                plans
                    .join(format!("session-{}", digest(&id.to_string())))
                    .join(PLAN)
            )
            .unwrap(),
            CONTENT,
            "{KEPT}"
        );
        assert_eq!(fs::read_to_string(destination).unwrap(), SECRET, "{KEPT}");
        let rewritten = fs::read_to_string(
            temporary
                .path()
                .join("sessions/archive")
                .join(id.to_string())
                .join("1.jsonl"),
        )
        .unwrap();
        let lines: Vec<Value> = rewritten
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines[0]["id"], id.to_string(), "{KEPT}");
        assert_eq!(
            lines[1]["d"]["id"],
            canonical(id::Item::PREFIX, &old).unwrap(),
            "{KEPT}"
        );
        assert_eq!(lines[1]["d"]["text"], old, "{KEPT}");
        connection
            .execute(
                "INSERT INTO state VALUES ('global', ?1, 'true', 0)",
                params![PENDING_KEY],
            )
            .unwrap();
        finish(connection, &state).unwrap();
        assert!(!pending(connection).unwrap(), "{COMPLETE}");
    }

    #[cfg(unix)]
    #[test_case(false; "source_link")]
    #[test_case(true; "destination_link")]
    fn rename_never_follows_symlinks(destination_link: bool) {
        let temporary = TempDir::new().unwrap();
        let source = temporary.path().join("old");
        let destination = temporary.path().join("new");
        let outside = temporary.path().join("outside");
        fs::write(&outside, SECRET).unwrap();
        if destination_link {
            fs::write(&source, CONTENT).unwrap();
            symlink(&outside, &destination).unwrap();
        } else {
            symlink(&outside, &source).unwrap();
        }
        assert!(rename(&source, &destination).is_err(), "{KEPT}");
        assert_eq!(fs::read_to_string(outside).unwrap(), SECRET, "{KEPT}");
    }
}
