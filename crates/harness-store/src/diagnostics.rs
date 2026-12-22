//! Aggregate native tool activity without exporting a transcript.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use rusqlite::{Connection, OpenFlags};
use serde::Serialize;

use crate::HistoryError;

#[derive(Default, Serialize)]
pub struct ToolStats {
    pub calls: usize,
    pub errors: usize,
    pub result_bytes: usize,
}

#[derive(Default, Serialize)]
pub struct Activity {
    pub tools: BTreeMap<&'static str, ToolStats>,
    pub tool_rounds: usize,
    pub multi_call_rounds: usize,
    pub same_path_siblings: usize,
    pub consecutive_shell_rounds: usize,
    pub edit_errors: BTreeMap<String, usize>,
    pub shell_nonzero_exits: usize,
    pub shell_timeouts: usize,
    pub requested_lines: usize,
    pub overlap_lines: usize,
    pub unmatched_results: usize,
}

fn label(name: &str) -> &'static str {
    match name {
        "read_file" => "read_file",
        "search_files" => "search_files",
        "find_files" => "find_files",
        "retrieve_original" => "retrieve_original",
        "run_shell" => "run_shell",
        "task_output" => "task_output",
        "edit_file" => "edit_file",
        "write_file" => "write_file",
        "web_fetch" => "web_fetch",
        "web_search" => "web_search",
        "spawn_agents" => "spawn_agents",
        _ => "other",
    }
}

/// One read-only query. SQL projects call identifiers, tool names and
/// read coordinates. Neither message bodies nor command strings cross it.
pub fn scan(db: &Path, since: i64, session: Option<&str>) -> Result<Activity, HistoryError> {
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut stmt = conn.prepare(
        "WITH events AS (
            SELECT m.session_id,m.seq,m.role,t.key AS position,
            json_extract(t.value,'$.function.name') AS name,
            COALESCE(json_extract(t.value,'$.id'),json_extract(m.raw_json,'$.tool_call_id')) AS call_id,
            CASE WHEN json_extract(t.value,'$.function.name')='read_file'
              AND json_valid(json_extract(t.value,'$.function.arguments'))
              THEN json_extract(t.value,'$.function.arguments') END AS args,
            length(CAST(m.raw_json AS BLOB)) AS bytes,
            CASE WHEN m.role='tool' THEN json_extract(m.raw_json,'$.content') END AS result
            FROM messages m JOIN sessions s ON s.id=m.session_id
            LEFT JOIN json_each(m.raw_json,'$.tool_calls') t ON m.role='assistant'
            WHERE s.source='' AND m.created_at>=?1 AND (?2 IS NULL OR m.session_id=?2)
        )
        SELECT session_id,seq,role,name,call_id,bytes,
            CASE
                WHEN result LIKE 'tool error:%' THEN
                    CASE
                        WHEN result LIKE '%changed on disk since%' THEN 'stale'
                        WHEN result LIKE '%before editing it%' OR result LIKE '%were elided in your read%' THEN 'unread'
                        WHEN result LIKE '%old_string%not found%whitespace differs%' THEN 'whitespace'
                        WHEN result LIKE '%old_string%not found%line-number/tab%' THEN 'line_numbers'
                        WHEN result LIKE '%old_string%not found%' THEN 'no_match'
                        WHEN result LIKE '%old_string%matches%times%' THEN 'ambiguous'
                        ELSE 'other'
                    END
                WHEN result GLOB 'exit_code: [1-9]*' THEN 'nonzero'
                WHEN result LIKE 'exit_code: timeout%' THEN 'timeout'
            END AS status,
            CASE WHEN json_type(args,'$.path')='text' THEN json_extract(args,'$.path') END,
            CASE WHEN json_type(args,'$.offset')='integer' THEN json_extract(args,'$.offset') END,
            CASE WHEN json_type(args,'$.limit')='integer' THEN json_extract(args,'$.limit') END
        FROM events ORDER BY session_id, seq,position")?;
    let mut rows = stmt.query(rusqlite::params![since, session])?;
    let mut stats = Activity::default();
    let mut current = String::new();
    let mut calls = HashMap::new();
    let mut paths = HashSet::new();
    let mut windows = HashMap::<String, HashSet<i64>>::new();
    let mut previous_seq = None;
    let mut shell = false;
    let mut previous_shell = false;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let seq: i64 = row.get(1)?;
        let role: String = row.get(2)?;
        let call_id: Option<String> = row.get(4)?;
        if id != current {
            current = id;
            windows.clear();
            calls.clear();
            previous_seq = None;
            shell = false;
        }
        if role == "tool" {
            if let Some(tool) = call_id.and_then(|id| calls.remove(&id)) {
                let t = stats.tools.entry(tool).or_default();
                t.result_bytes += row.get::<_, usize>(5)?;
                match row.get::<_, Option<String>>(6)?.as_deref() {
                    None => {}
                    Some("nonzero") => {
                        stats.shell_nonzero_exits += usize::from(tool == "run_shell")
                    }
                    Some("timeout") => stats.shell_timeouts += usize::from(tool == "run_shell"),
                    Some(reason) => {
                        t.errors += 1;
                        if tool == "edit_file" {
                            *stats.edit_errors.entry(reason.to_owned()).or_default() += 1;
                        }
                    }
                }
            } else {
                stats.unmatched_results += 1;
            }
            continue;
        }
        let name: Option<String> = row.get(3)?;
        let Some(name) = name else {
            windows.clear();
            shell = false;
            continue;
        };
        let tool = label(&name);
        if previous_seq != Some(seq) {
            previous_seq = Some(seq);
            paths.clear();
            calls.clear();
            stats.tool_rounds += 1;
            previous_shell = shell;
            shell = false;
        } else if calls.len() == 1 {
            stats.multi_call_rounds += 1;
        }
        if tool == "run_shell" && !shell {
            stats.consecutive_shell_rounds += usize::from(previous_shell);
            shell = true;
        }
        if let Some(id) = call_id {
            calls.insert(id, tool);
        }
        stats.tools.entry(tool).or_default().calls += 1;
        if !matches!(
            tool,
            "read_file" | "find_files" | "search_files" | "retrieve_original"
        ) {
            windows.clear();
        }
        if let Some(path) = row.get::<_, Option<String>>(7)? {
            if !paths.insert(path.clone()) {
                stats.same_path_siblings += 1;
            }
            let first = row.get::<_, Option<i64>>(8)?.unwrap_or(1).max(1);
            if let Some(limit @ 1..=2000) = row.get::<_, Option<i64>>(9)? {
                let lines = windows.entry(path).or_default();
                for n in first..first.saturating_add(limit) {
                    stats.requested_lines += 1;
                    if !lines.insert(n) {
                        stats.overlap_lines += 1;
                    }
                }
            }
        }
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HistoryStore, SessionMeta};
    use serde_json::json;

    #[test]
    fn private_values_stay_local_and_ids_are_scoped_to_the_reply() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("history.sqlite");
        let store = HistoryStore::open(&db).unwrap();
        let session = store.create_session(&SessionMeta::default()).unwrap();
        let call = |id: &str, name: &str, start| {
            json!({"id":id,"function":{"name":name,
            "arguments":json!({"path":"secret.rs","offset":start,"limit":20,"command":"secret"}).to_string()}})
        };
        for m in [
            json!({"role":"user","content":"secret"}),
            json!({"role":"assistant","tool_calls":[call("r","read_file",1),call("b","read_file",11)]}),
            json!({"role":"tool","tool_call_id":"b","content":"secret"}),
            json!({"role":"tool","tool_call_id":"r","content":"secret"}),
            json!({"role":"assistant","tool_calls":[call("b","secret_plugin",10)]}),
            json!({"role":"tool","tool_call_id":"b","content":"tool error: secret"}),
            json!({"role":"assistant","tool_calls":[call("r","read_file",1),call("s","run_shell",1)]}),
            json!({"role":"tool","tool_call_id":"s","content":"exit_code: 1\nsecret"}),
            json!({"role":"assistant","tool_calls":[call("r","edit_file",1),call("s","run_shell",1)]}),
            json!({"role":"tool","tool_call_id":"r","content":"tool error: invalid arguments: `old_string` not found in file secret"}),
            json!({"role":"tool","tool_call_id":"s","content":"exit_code: 0\nsecret"}),
        ] {
            store.append_message(&session, &m).unwrap();
        }
        let stats = scan(&db, 0, None).unwrap();
        assert_eq!(stats.tools["read_file"].calls, 3);
        assert_eq!(stats.tools["other"].errors, 1);
        assert_eq!(stats.same_path_siblings, 1);
        assert_eq!(stats.consecutive_shell_rounds, 1);
        assert_eq!(stats.shell_nonzero_exits, 1);
        assert_eq!(stats.tools["run_shell"].errors, 0);
        assert_eq!(stats.edit_errors["no_match"], 1);
        assert_eq!(stats.overlap_lines, 10);
        let safe = serde_json::to_string(&stats).unwrap();
        assert!(!safe.contains("secret") && !safe.contains(&session));
        assert!(scan(&db, 0, Some("another")).unwrap().tools.is_empty());
    }
}
