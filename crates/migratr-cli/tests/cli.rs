use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;
use sha2::{Digest, Sha256};
use tempfile::TempDir;

struct Project {
    root: TempDir,
}

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Run {
    /// The whole of stdout as one JSON document.
    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("stdout is not one JSON document ({e}): {}", self.stdout))
    }
}

impl Project {
    fn new() -> Self {
        let root = TempDir::new().expect("tempdir");
        fs::create_dir(root.path().join("migrations")).expect("migrations dir");
        Self { root }
    }

    fn db(&self) -> PathBuf {
        self.root.path().join("app.db")
    }

    fn dir(&self) -> PathBuf {
        self.root.path().join("migrations")
    }

    fn schema(&self) -> Option<String> {
        fs::read_to_string(self.dir().join("schema.json")).ok()
    }

    fn run(&self, args: &[&str]) -> Run {
        let output = Command::new(env!("CARGO_BIN_EXE_migratr"))
            .arg("--db")
            .arg(self.db())
            .arg("--dir")
            .arg(self.dir())
            .args(args)
            .output()
            .expect("run migratr");
        Run {
            code: output.status.code().expect("exit code"),
            stdout: String::from_utf8(output.stdout).expect("utf8 stdout"),
            stderr: String::from_utf8(output.stderr).expect("utf8 stderr"),
        }
    }

    /// Scaffolds a migration and returns its path.
    fn new_migration(&self, args: &[&str]) -> PathBuf {
        let mut full = vec!["--json", "new"];
        full.extend(args);
        let run = self.run(&full);
        assert_eq!(run.code, 0, "{}", run.stdout);
        PathBuf::from(run.json()["path"].as_str().expect("path").to_string())
    }
}

fn files_under(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return found;
    };
    for entry in entries {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            found.extend(files_under(&path));
        } else {
            found.push(path.to_string_lossy().into_owned());
        }
    }
    found.sort();
    found
}

#[test]
fn every_command_writes_one_json_document_on_success_and_on_failure() {
    let p = Project::new();

    let ok_runs: Vec<(&str, Vec<&str>)> = vec![
        ("new", vec!["new", "create_users", "id:integer:pk"]),
        ("plan", vec!["plan"]),
        ("up", vec!["up"]),
        ("status", vec!["status"]),
        ("down", vec!["down"]),
    ];
    for (command, args) in ok_runs {
        let mut full = vec!["--json"];
        full.extend(args);
        let run = p.run(&full);
        assert_eq!(run.code, 0, "{command}: {}", run.stdout);
        let doc = run.json();
        assert_eq!(doc["command"], command);
        assert_eq!(doc["status"], "ok");
    }

    let failing: Vec<(&str, Vec<&str>)> = vec![
        ("new", vec!["new", "create_users"]),
        ("plan", vec!["plan", "down", "--steps", "1"]),
        ("up", vec!["up", "--to", "1"]),
        ("status", vec!["status"]),
        ("down", vec!["down"]),
        ("restore", vec!["restore"]),
    ];
    // Break the directory so every command that reads it fails.
    fs::write(p.dir().join("20990101000000_bad.json"), "not json").expect("write bad");
    for (command, args) in failing {
        let mut full = vec!["--json"];
        full.extend(args);
        let run = p.run(&full);
        assert_ne!(run.code, 0, "{command} should fail");
        let doc = run.json();
        assert_eq!(doc["command"], command);
        assert_eq!(doc["status"], "error");
        assert!(doc["code"].as_str().is_some_and(|c| !c.is_empty()));
        assert!(doc["message"].as_str().is_some_and(|m| !m.is_empty()));
    }
}

#[test]
fn a_usage_error_under_json_is_one_document_with_exit_code_two() {
    let p = Project::new();
    let run = p.run(&["--json", "up", "--to", "not-a-number"]);
    assert_eq!(run.code, 2);
    let doc = run.json();
    assert_eq!(doc["command"], "up");
    assert_eq!(doc["code"], "usage");
}

#[test]
fn logs_and_errors_stay_off_stdout_without_json() {
    let p = Project::new();
    fs::write(p.dir().join("20990101000000_bad.json"), "not json").expect("write bad");
    let run = p.run(&["up"]);
    assert_eq!(run.code, 1);
    assert!(run.stdout.is_empty());
    assert!(run.stderr.contains("error [parse]"), "{}", run.stderr);
}

#[test]
fn up_and_down_write_schema_json_and_a_failed_run_leaves_it_alone() {
    let p = Project::new();
    p.new_migration(&["create_users", "id:integer:pk"]);
    assert!(p.schema().is_none());

    assert_eq!(p.run(&["up"]).code, 0);
    let after_up = p.schema().expect("schema.json after up");
    assert!(after_up.contains("CREATE TABLE"), "{after_up}");

    assert_eq!(p.run(&["down"]).code, 0);
    let after_down = p.schema().expect("schema.json after down");
    assert_ne!(after_up, after_down);

    // A migration whose SQL fails is rolled back and leaves schema.json as it was.
    fs::write(
        p.dir().join("20990101000000_broken.json"),
        r#"{"up":[{"op":"raw_sql","up":"THIS IS NOT SQL"}]}"#,
    )
    .expect("write broken");
    let failed = p.run(&["--json", "up"]);
    assert_eq!(failed.code, 1, "{}", failed.stdout);
    assert_eq!(failed.json()["code"], "apply_failed");
    assert_eq!(p.schema().as_deref(), Some(after_down.as_str()));
}

#[test]
fn plan_prints_the_sql_up_runs_and_changes_nothing() {
    let p = Project::new();
    p.new_migration(&["create_users", "id:integer:pk", "name:text"]);

    let plan = p.run(&["--json", "plan"]).json();
    let statements: Vec<&str> = plan["steps"][0]["statements"]
        .as_array()
        .expect("statements")
        .iter()
        .map(|s| s.as_str().expect("statement"))
        .collect();
    assert_eq!(plan["steps"][0]["destructive"], false);
    assert!(!p.db().exists(), "plan created the database");
    assert!(p.schema().is_none());

    assert_eq!(p.run(&["up"]).code, 0);
    let schema = p.schema().expect("schema.json");
    let create = statements
        .iter()
        .find(|s| s.starts_with("CREATE TABLE \"users\""))
        .expect("plan has the CREATE TABLE");
    let stored = create.replace('\\', "\\\\").replace('"', "\\\"");
    assert!(
        schema.contains(&stored),
        "up stored different SQL than plan printed:\n{create}\n{schema}"
    );
}

/// The SHA-256 of a plan step's statements without the ledger's own, joined with a newline.
fn operations_hash(step: &Value) -> String {
    let operations: Vec<&str> = step["statements"]
        .as_array()
        .expect("statements")
        .iter()
        .map(|s| s.as_str().expect("statement"))
        .filter(|s| !s.contains("_migratr_migrations"))
        .collect();
    format!("{:x}", Sha256::digest(operations.join("\n")))
}

#[test]
fn up_records_the_hash_of_the_statements_plan_printed() {
    let p = Project::new();
    p.new_migration(&["create_users", "id:integer:pk"]);
    p.new_migration(&["add_email_to_users", "email:text"]);

    let plan = p.run(&["--json", "plan"]).json();
    assert_eq!(p.run(&["up"]).code, 0);

    let conn = rusqlite::Connection::open(p.db()).expect("open");
    let steps = plan["steps"].as_array().expect("steps");
    assert_eq!(steps.len(), 2);
    for step in steps {
        let version = step["version"].as_i64().expect("version");
        let recorded: String = conn
            .query_row(
                "SELECT up_hash FROM _migratr_migrations WHERE version = ?1",
                [version],
                |row| row.get(0),
            )
            .expect("up_hash");
        assert_eq!(recorded, operations_hash(step), "{step}");
    }
}

#[test]
fn up_records_the_hash_of_the_rebuild_plan_down_prints_right_after() {
    let p = Project::new();
    let column = |name: &str| format!(r#"{{"name": "{name}", "type": "INTEGER"}}"#);
    fs::write(
        p.dir().join("20260101000001_tables.json"),
        format!(
            r#"{{"up": [
              {{"op": "create_table", "table": "orgs", "columns": [{{"name": "id", "type": "INTEGER", "primary_key": 1}}]}},
              {{"op": "create_table", "table": "users", "columns": [{{"name": "id", "type": "INTEGER", "primary_key": 1}}, {}]}}
            ]}}"#,
            column("org_id")
        ),
    )
    .expect("write tables");
    fs::write(
        p.dir().join("20260101000002_users_org.json"),
        r#"{"up": [{"op": "add_foreign_key", "table": "users", "columns": ["org_id"],
            "references": {"table": "orgs", "columns": ["id"]}}]}"#,
    )
    .expect("write foreign key");

    assert_eq!(p.run(&["up"]).code, 0);
    let plan = p.run(&["--json", "plan", "down"]).json();
    let step = &plan["steps"][0];
    assert_eq!(step["version"], 20_260_101_000_002_u64);
    assert!(
        step["statements"].as_array().is_some_and(|s| s.len() > 2),
        "{step}"
    );

    let conn = rusqlite::Connection::open(p.db()).expect("open");
    let recorded: String = conn
        .query_row(
            "SELECT down_hash FROM _migratr_migrations WHERE version = 20260101000002",
            [],
            |row| row.get(0),
        )
        .expect("down_hash");
    assert_eq!(recorded, operations_hash(step));
}

#[test]
fn plan_leaves_database_snapshots_and_schema_json_unchanged() {
    let p = Project::new();
    p.new_migration(&["create_users", "id:integer:pk"]);
    assert_eq!(p.run(&["up"]).code, 0);
    p.new_migration(&["drop_users"]);

    let db_before = fs::read(p.db()).expect("db");
    let schema_before = p.schema();
    let files_before = files_under(p.root.path());

    let plan = p.run(&["--json", "plan"]).json();
    let step = &plan["steps"][0];
    assert_eq!(step["destructive"], true);
    assert!(
        step["snapshot"]
            .as_str()
            .is_some_and(|s| s.ends_with("_up.db")),
        "{step}"
    );
    assert!(plan["database_bytes"].as_u64().is_some_and(|b| b > 0));

    assert_eq!(fs::read(p.db()).expect("db"), db_before);
    assert_eq!(p.schema(), schema_before);
    assert_eq!(files_under(p.root.path()), files_before);
}

#[test]
fn plan_to_stops_after_the_named_version_and_conflicts_with_a_direction() {
    let p = Project::new();
    p.new_migration(&["create_users", "id:integer:pk"]);
    p.new_migration(&["create_posts", "id:integer:pk"]);
    let first = version_of(&p, 0);

    let plan = p.run(&["--json", "plan", "--to", &first]).json();
    assert_eq!(plan["direction"], "up");
    assert_eq!(plan["steps"].as_array().map(Vec::len), Some(1));

    let both = p.run(&["--json", "plan", "--to", &first, "down"]);
    assert_eq!(both.code, 2);
    assert_eq!(both.json()["code"], "usage");
}

#[test]
fn plan_down_reports_the_reverted_steps() {
    let p = Project::new();
    p.new_migration(&["create_users", "id:integer:pk"]);
    assert_eq!(p.run(&["up"]).code, 0);

    let plan = p.run(&["--json", "plan", "down"]).json();
    assert_eq!(plan["direction"], "down");
    let statements = plan["steps"][0]["statements"].to_string();
    assert!(statements.contains("DROP TABLE"), "{statements}");
    assert_eq!(plan["steps"][0]["destructive"], true);
}

#[test]
fn status_reports_applied_pending_mismatch_and_missing() {
    let p = Project::new();
    let first = p.new_migration(&["create_users", "id:integer:pk"]);
    p.new_migration(&["create_posts", "id:integer:pk"]);
    p.new_migration(&["create_tags", "id:integer:pk"]);
    assert_eq!(p.run(&["up", "--to", &version_of(&p, 1)]).code, 0);

    let doc = p.run(&["--json", "status"]).json();
    let states: Vec<&str> = doc["migrations"]
        .as_array()
        .expect("migrations")
        .iter()
        .map(|m| m["state"].as_str().expect("state"))
        .collect();
    assert_eq!(states, ["applied", "applied", "pending"]);
    assert!(doc["migrations"][0]["applied_at"].is_string());
    assert!(doc["migrations"][2]["applied_at"].is_null());
    assert_eq!(doc["migrations"][0]["checksum_mismatch"], false);

    let text = fs::read_to_string(&first).expect("read");
    fs::write(&first, text.replace("\"id\"", "\"ident\"")).expect("edit");
    let edited = p.run(&["--json", "status"]).json();
    assert_eq!(edited["status"], "ok", "{edited}");
    assert_eq!(edited["migrations"][0]["checksum_mismatch"], true);

    fs::remove_file(&first).expect("remove");
    let gone = p.run(&["--json", "status"]).json();
    assert_eq!(gone["missing"][0]["version"], version_number(&first));
}

#[test]
fn an_edited_applied_migration_under_json_says_to_restore_and_write_a_new_one() {
    let p = Project::new();
    let first = p.new_migration(&["create_users", "id:integer:pk"]);
    assert_eq!(p.run(&["up"]).code, 0);
    let text = fs::read_to_string(&first).expect("read");
    fs::write(&first, text.replace("\"id\"", "\"ident\"")).expect("edit");

    let run = p.run(&["--json", "up"]);

    assert_ne!(run.code, 0);
    let doc = run.json();
    assert_eq!(doc["status"], "error");
    assert_eq!(doc["code"], "checksum_mismatch");
    let message = doc["message"].as_str().expect("message");
    assert!(message.contains("create_users"), "{message}");
    assert!(
        message.contains("Applied migrations are not edited"),
        "{message}"
    );
    assert!(
        message.contains(
            "restore the file to what was applied, then write a new migration for the change"
        ),
        "{message}"
    );
}

#[test]
fn down_says_data_is_not_restored_and_points_at_the_snapshot() {
    let p = Project::new();
    p.new_migration(&["create_users", "id:integer:pk"]);
    assert_eq!(p.run(&["up"]).code, 0);

    let run = p.run(&["down"]);
    assert_eq!(run.code, 0);
    assert!(run.stdout.contains("not restored"), "{}", run.stdout);
    assert!(run.stdout.contains("snapshot"), "{}", run.stdout);

    let doc = p.run(&["--json", "status"]).json();
    assert!(doc["latest_snapshot"].is_string());
}

#[test]
fn restore_needs_yes_and_then_replaces_the_database() {
    let p = Project::new();
    p.new_migration(&["create_users", "id:integer:pk"]);
    assert_eq!(p.run(&["up"]).code, 0);
    p.new_migration(&["drop_users"]);
    assert_eq!(p.run(&["up"]).code, 0);

    let refused = p.run(&["--json", "restore"]);
    assert_eq!(refused.code, 1);
    assert_eq!(refused.json()["code"], "restore_not_confirmed");

    let done = p.run(&["--json", "restore", "--yes"]);
    assert_eq!(done.code, 0, "{}", done.stdout);
    let doc = done.json();
    assert_eq!(doc["restored"], true);
    assert_eq!(doc["removed"].as_array().map(Vec::len), Some(1));
}

fn version_of(p: &Project, index: usize) -> String {
    let doc = p.run(&["--json", "status"]).json();
    doc["migrations"][index]["version"].to_string()
}

fn version_number(path: &Path) -> u64 {
    path.file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.split('_').next())
        .and_then(|v| v.parse().ok())
        .expect("version in file name")
}

#[test]
fn plan_refuses_an_added_foreign_key_over_a_missing_parent_as_up_does() {
    let p = Project::new();
    let write = |name: &str, text: &str| fs::write(p.dir().join(name), text).expect("migration");
    write(
        "20260101000000_create_tables.json",
        r#"{"up": [
          {"op": "create_table", "table": "customers", "columns": [{"name": "id", "type": "TEXT", "primary_key": 1}]},
          {"op": "create_table", "table": "orders", "columns": [{"name": "id", "type": "TEXT", "primary_key": 1},
            {"name": "customer_id", "type": "TEXT"}]},
          {"op": "raw_sql", "up": "INSERT INTO orders VALUES ('o1', 'nobody')", "down": "DELETE FROM orders"}]}"#,
    );
    assert_eq!(p.run(&["up"]).code, 0);
    write(
        "20260101000001_add_foreign_key.json",
        r#"{"up": [{"op": "add_foreign_key", "table": "orders", "columns": ["customer_id"],
          "references": {"table": "customers", "columns": ["id"]}}]}"#,
    );
    let plan = p.run(&["--json", "plan"]);
    let up = p.run(&["--json", "up"]);
    assert_ne!(plan.code, 0, "plan passed what up refuses");
    assert_eq!(up.json()["code"], "foreign_key_violation");
    assert_eq!(
        plan.json()["code"],
        up.json()["code"],
        "plan refused differently from up"
    );
}

/// A rebuild names every table it touches in its plan, however far below the one that changes.
#[test]
fn plan_shows_each_table_a_rebuild_touches() {
    let p = Project::new();
    let write = |name: &str, text: &str| fs::write(p.dir().join(name), text).expect("migration");
    write(
        "20260101000000_shop.json",
        r#"{"up": [
          {"op": "create_table", "table": "artist", "columns": [
            {"name": "id", "type": "TEXT", "primary_key": 1}, {"name": "code", "type": "TEXT", "unique": true}]},
          {"op": "create_table", "table": "album", "columns": [
            {"name": "id", "type": "TEXT", "primary_key": 1}, {"name": "artist_id", "type": "TEXT",
             "references": {"table": "artist", "column": "id", "on_delete": "CASCADE"}}]},
          {"op": "create_table", "table": "sale", "columns": [
            {"name": "id", "type": "TEXT", "primary_key": 1}, {"name": "album_id", "type": "TEXT",
             "references": {"table": "album", "column": "id", "on_delete": "CASCADE"}}]}]}"#,
    );
    assert_eq!(p.run(&["up"]).code, 0);
    write(
        "20260101000001_no_code.json",
        r#"{"up": [{"op": "drop_column", "table": "artist",
          "column": {"name": "code", "type": "TEXT", "unique": true}}]}"#,
    );

    let plan = p.run(&["plan"]).stdout;

    for table in ["artist", "album", "sale"] {
        for step in [
            format!("FROM \"{table}\""),
            format!("DROP TABLE \"{table}\""),
            format!("RENAME TO \"{table}\""),
        ] {
            assert_eq!(plan.matches(&step).count(), 1, "{step} in\n{plan}");
        }
    }
}

#[test]
fn dev_brings_the_places_ledger_so_its_migrations_come_down_applied() {
    let Some(smugglr) = std::env::var_os("SMUGGLR").filter(|s| !s.is_empty()) else {
        panic!("set SMUGGLR to a smugglr with exec");
    };
    let project = Project::new();
    assert_eq!(
        project.run(&["new", "create_users", "id:integer:pk"]).code,
        0
    );
    assert_eq!(project.run(&["up"]).code, 0);
    let place = project.root.path().join("place.db");
    fs::rename(project.db(), &place).expect("the migrated database becomes the place");
    let config = project.root.path().join("migratr.jsonc");
    fs::write(
        &config,
        serde_json::json!({ "smuggl": place, "loud": false }).to_string(),
    )
    .expect("settings");

    let output = Command::new(env!("CARGO_BIN_EXE_migratr"))
        .arg("--db")
        .arg(project.db())
        .arg("--dir")
        .arg(project.dir())
        .arg("--config")
        .arg(&config)
        .arg("dev")
        .env("SMUGGLR", smugglr)
        .env("XDG_CONFIG_HOME", project.root.path().join("cfg"))
        .env("HOME", project.root.path().join("home"))
        .output()
        .expect("run migratr dev");
    assert!(output.status.success(), "{output:?}");

    let config = config.to_str().expect("utf8 path");
    let status = project
        .run(&["--json", "--config", config, "status"])
        .json();
    let states: Vec<&str> = status["migrations"]
        .as_array()
        .expect("migrations")
        .iter()
        .map(|m| m["state"].as_str().expect("state"))
        .collect();
    assert_eq!(states, vec!["applied"], "{status}");
    let up = project.run(&["--json", "--config", config, "up"]).json();
    assert_eq!(up["applied"], serde_json::json!([]), "{up}");
}

#[test]
fn a_later_dev_carries_only_the_migrations_the_place_held() {
    let Some(smugglr) = std::env::var_os("SMUGGLR").filter(|s| !s.is_empty()) else {
        panic!("set SMUGGLR to a smugglr with exec");
    };
    let project = Project::new();
    // The place: what migration N makes, with no ledger, so the first dev adopts it.
    assert_eq!(
        project.run(&["new", "create_users", "id:integer:pk"]).code,
        0
    );
    assert_eq!(project.run(&["up"]).code, 0);
    let place = project.root.path().join("place.db");
    rusqlite::Connection::open(&place)
        .expect("open place")
        .execute_batch("CREATE TABLE users (id INTEGER PRIMARY KEY)")
        .expect("place");
    fs::remove_file(project.db()).expect("start with no local database");
    let config = project.root.path().join("migratr.jsonc");
    fs::write(
        &config,
        serde_json::json!({ "smuggl": place, "loud": false }).to_string(),
    )
    .expect("settings");
    let config = config.to_str().expect("utf8 path");
    let dev = || {
        Command::new(env!("CARGO_BIN_EXE_migratr"))
            .arg("--db")
            .arg(project.db())
            .arg("--dir")
            .arg(project.dir())
            .args(["--config", config, "dev"])
            .env("SMUGGLR", &smugglr)
            .env("XDG_CONFIG_HOME", project.root.path().join("cfg"))
            .env("HOME", project.root.path().join("home"))
            .output()
            .expect("run migratr dev")
    };
    let first = dev();
    assert!(first.status.success(), "{first:?}");
    assert!(String::from_utf8_lossy(&first.stdout).contains("adopted the place"));

    // N+1, applied to the local database only.
    assert_eq!(
        project
            .run(&["--config", config, "new", "create_widgets", "id:integer:pk"])
            .code,
        0
    );
    let up = project.run(&["--json", "--config", config, "up"]).json();
    assert_eq!(up["applied"].as_array().map(Vec::len), Some(1), "{up}");

    // Two devs in the same second name their snapshots alike (rafters-studio/migratr#86).
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let second = dev();
    assert!(second.status.success(), "{second:?}");

    let status = project
        .run(&["--json", "--config", config, "status"])
        .json();
    let states: Vec<(&str, &str)> = status["migrations"]
        .as_array()
        .expect("migrations")
        .iter()
        .map(|m| {
            (
                m["name"].as_str().expect("name"),
                m["state"].as_str().expect("state"),
            )
        })
        .collect();
    assert_eq!(
        states,
        vec![("create_users", "applied"), ("create_widgets", "pending")],
        "{status}"
    );
    let tables: i64 = rusqlite::Connection::open(project.db())
        .expect("open local")
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'widgets'",
            [],
            |row| row.get(0),
        )
        .expect("count");
    assert_eq!(tables, 0, "the local schema has no widgets table");
}
