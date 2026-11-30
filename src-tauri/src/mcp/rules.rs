//! Fork: filing rules + inbox triage for routine mail work.
//!
//! Rules live in an own table (`fork_rules`, created on start — not an upstream
//! migration, so upstream migration numbers never collide). A rule matches a
//! message by sender, domain, recipient, subject or "the user replied in this
//! thread", optionally narrowed by a subject condition, and then moves it into
//! a folder (created on first use), marks it junk, archives, deletes or marks
//! it read. Rules run in `priority` order; the first match wins.
//!
//! New inbox mail runs through the rules as it arrives; `apply` runs them over
//! what is already there. Outside the inbox (trash, junk) only `move` rules
//! apply — that is how receipts and tickets are rescued from the bin.

use crate::commands::mail;
use crate::db::Db;
use crate::error::{Result, SkimError};
use crate::state::AppState;
use rusqlite::{params, Connection};
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};
use tauri::{AppHandle, Manager};

pub const FIELDS: &[&str] = &["from", "domain", "to", "subject", "replied"];
pub const ACTIONS: &[&str] = &["move", "junk", "archive", "delete", "read"];
pub const SCOPES: &[&str] = &["inbox", "trash", "junk", "archive"];
/// Messages per IMAP op: big moves go out in slices.
const CHUNK: usize = 500;

pub fn ensure_schema(db: &Db) -> Result<()> {
    db.with(|c| {
        c.execute_batch(
            "CREATE TABLE IF NOT EXISTS fork_rules (
               id          INTEGER PRIMARY KEY,
               account_id  TEXT,
               field       TEXT NOT NULL,
               pattern     TEXT NOT NULL,
               action      TEXT NOT NULL,
               dest_folder TEXT,
               note        TEXT,
               hits        INTEGER NOT NULL DEFAULT 0,
               created_at  INTEGER NOT NULL
             );",
        )?;
        let cols: Vec<String> = c
            .prepare("PRAGMA table_info(fork_rules)")?
            .query_map([], |r| r.get::<_, String>(1))?
            .collect::<rusqlite::Result<_>>()?;
        if !cols.iter().any(|c| c == "priority") {
            c.execute_batch(
                "ALTER TABLE fork_rules ADD COLUMN priority INTEGER;
                 UPDATE fork_rules SET priority = id * 10 WHERE priority IS NULL;",
            )?;
        }
        if !cols.iter().any(|c| c == "and_subject") {
            c.execute_batch("ALTER TABLE fork_rules ADD COLUMN and_subject TEXT;")?;
        }
        Ok(())
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    pub id: i64,
    /// `None` = every account.
    pub account_id: Option<String>,
    pub field: String,
    /// Alternatives separated by `|`.
    pub pattern: String,
    pub action: String,
    pub dest_folder: Option<String>,
    pub note: Option<String>,
    pub hits: i64,
    /// Lower runs first.
    pub priority: i64,
    /// Extra condition: subject contains one of these (`|`-separated).
    pub and_subject: Option<String>,
}

pub fn list(c: &Connection) -> rusqlite::Result<Vec<Rule>> {
    let mut st = c.prepare(
        "SELECT id, account_id, field, pattern, action, dest_folder, note, hits,
                COALESCE(priority, id * 10), and_subject
           FROM fork_rules ORDER BY COALESCE(priority, id * 10), id",
    )?;
    let rows = st.query_map([], |r| {
        Ok(Rule {
            id: r.get(0)?,
            account_id: r.get(1)?,
            field: r.get(2)?,
            pattern: r.get(3)?,
            action: r.get(4)?,
            dest_folder: r.get(5)?,
            note: r.get(6)?,
            hits: r.get(7)?,
            priority: r.get(8)?,
            and_subject: r.get(9)?,
        })
    })?;
    rows.collect()
}

pub fn validate(field: &str, action: &str, dest: Option<&str>, pattern: &str) -> Result<()> {
    if !FIELDS.contains(&field) {
        return Err(SkimError::other(
            "rules",
            format!("field must be one of {FIELDS:?}"),
        ));
    }
    if !ACTIONS.contains(&action) {
        return Err(SkimError::other(
            "rules",
            format!("action must be one of {ACTIONS:?}"),
        ));
    }
    if action == "move" && dest.is_none_or(|d| d.trim().is_empty()) {
        return Err(SkimError::other("rules", "action move needs dest_folder"));
    }
    if field != "replied" && pattern.trim().is_empty() {
        return Err(SkimError::other("rules", "pattern is empty"));
    }
    Ok(())
}

pub struct NewRule<'a> {
    pub account_id: Option<&'a str>,
    pub field: &'a str,
    pub pattern: &'a str,
    pub action: &'a str,
    pub dest: Option<&'a str>,
    pub note: Option<&'a str>,
    pub priority: Option<i64>,
    pub and_subject: Option<&'a str>,
}

fn norm(p: &str) -> String {
    p.split('|')
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("|")
}

pub fn insert(c: &Connection, r: &NewRule) -> rusqlite::Result<i64> {
    c.execute(
        "INSERT INTO fork_rules (account_id, field, pattern, action, dest_folder, note, created_at, priority, and_subject)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, strftime('%s','now'), ?7, ?8)",
        params![
            r.account_id,
            r.field,
            norm(r.pattern),
            r.action,
            r.dest.map(str::trim),
            r.note,
            r.priority,
            r.and_subject.map(norm).filter(|s| !s.is_empty()),
        ],
    )?;
    let id = c.last_insert_rowid();
    if r.priority.is_none() {
        c.execute(
            "UPDATE fork_rules SET priority = id * 10 WHERE id = ?1",
            [id],
        )?;
    }
    Ok(id)
}

/// The bits of a message a rule looks at.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub id: i64,
    pub account_id: String,
    pub from_addr: String,
    pub to_addrs: String,
    pub subject: String,
    /// The user sent a message in this message's thread.
    pub replied: bool,
    /// Role of the folder it sits in (inbox, trash, junk, archive).
    pub role: String,
}

pub fn matches(rule: &Rule, m: &Candidate) -> bool {
    if rule.account_id.as_ref().is_some_and(|a| *a != m.account_id) {
        return false;
    }
    let from = m.from_addr.to_lowercase();
    let to = m.to_addrs.to_lowercase();
    let subject = m.subject.to_lowercase();
    let hit = |p: &str| match rule.field.as_str() {
        "from" => from == p,
        "domain" => from.ends_with(&format!("@{p}")) || from.ends_with(&format!(".{p}")),
        "to" => to.contains(p),
        "subject" => subject.contains(p),
        _ => false,
    };
    let main = if rule.field == "replied" {
        m.replied
    } else {
        rule.pattern.split('|').any(hit)
    };
    main && rule
        .and_subject
        .as_deref()
        .is_none_or(|alts| alts.split('|').any(|a| subject.contains(a)))
}

fn candidates(
    c: &Connection,
    ids: Option<&[i64]>,
    account: Option<&str>,
    scope: &[String],
) -> rusqlite::Result<Vec<Candidate>> {
    // Threads the user took part in: any message of theirs in a sent folder.
    let replied: HashSet<i64> = c
        .prepare(
            "SELECT DISTINCT m.thread_id FROM messages m JOIN folders f ON f.id = m.folder_id
              WHERE f.role = 'sent' AND m.thread_id IS NOT NULL",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let roles: Vec<String> = scope
        .iter()
        .filter(|s| SCOPES.contains(&s.as_str()))
        .map(|s| format!("'{s}'"))
        .collect();
    let mut sql = format!(
        "SELECT m.id, m.account_id, COALESCE(m.from_addr,''),
                COALESCE(m.to_addrs,'') || COALESCE(m.cc_addrs,''),
                COALESCE(m.subject,''), m.thread_id, f.role
           FROM messages m JOIN folders f ON f.id = m.folder_id
          WHERE f.role IN ({})",
        if roles.is_empty() {
            "'inbox'".to_string()
        } else {
            roles.join(",")
        }
    );
    if let Some(ids) = ids {
        let list: Vec<String> = ids.iter().map(i64::to_string).collect();
        sql.push_str(&format!(" AND m.id IN ({})", list.join(",")));
    }
    let mut st = c.prepare(&sql)?;
    let rows = st.query_map([], |r| {
        let thread: Option<i64> = r.get(5)?;
        Ok(Candidate {
            id: r.get(0)?,
            account_id: r.get(1)?,
            from_addr: r.get(2)?,
            to_addrs: r.get(3)?,
            subject: r.get(4)?,
            replied: thread.is_some_and(|t| replied.contains(&t)),
            role: r.get(6)?,
        })
    })?;
    let mut out: Vec<Candidate> = rows.collect::<rusqlite::Result<_>>()?;
    if let Some(a) = account {
        out.retain(|m| m.account_id == a);
    }
    Ok(out)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Applied {
    pub rule_id: i64,
    pub action: String,
    pub dest_folder: Option<String>,
    pub account_id: String,
    /// Folder role the messages came from.
    pub from_role: String,
    pub count: usize,
    pub sample_subjects: Vec<String>,
}

/// Run the rules over mail in `scope` (default inbox; all of it, or `ids`).
/// First matching rule wins. Outside the inbox only `move` rules count, and a
/// message whose first match is anything else stays where it is. `dry_run`
/// only reports.
pub async fn apply(
    app: &AppHandle,
    ids: Option<Vec<i64>>,
    account: Option<String>,
    scope: Vec<String>,
    dry_run: bool,
) -> Result<Vec<Applied>> {
    let state = app.state::<AppState>();
    let (rules, msgs) = state
        .db
        .call(move |c| {
            Ok((
                list(c)?,
                candidates(c, ids.as_deref(), account.as_deref(), &scope)?,
            ))
        })
        .await?;
    if rules.is_empty() {
        return Ok(vec![]);
    }
    // (priority, rule id, account, role) → messages; IMAP moves are per account.
    let mut groups: BTreeMap<(i64, i64, String, String), Vec<Candidate>> = BTreeMap::new();
    for m in msgs {
        let Some(r) = rules.iter().find(|r| matches(r, &m)) else {
            continue;
        };
        if m.role != "inbox" && r.action != "move" {
            continue;
        }
        groups
            .entry((r.priority, r.id, m.account_id.clone(), m.role.clone()))
            .or_default()
            .push(m);
    }
    let mut out = Vec::new();
    for ((_, rule_id, account_id, role), ms) in groups {
        let rule = rules
            .iter()
            .find(|r| r.id == rule_id)
            .expect("grouped by existing rule");
        let ids: Vec<i64> = ms.iter().map(|m| m.id).collect();
        if !dry_run {
            for chunk in ids.chunks(CHUNK) {
                let chunk = chunk.to_vec();
                let st = app.state::<AppState>();
                match rule.action.as_str() {
                    "move" => {
                        mail::move_messages(app.clone(), st, chunk, None, rule.dest_folder.clone())
                            .await?
                    }
                    "junk" => mail::report_spam(app.clone(), st, chunk).await?,
                    "archive" => mail::archive_messages(app.clone(), st, chunk).await?,
                    "delete" => mail::delete_messages(app.clone(), st, chunk).await?,
                    "read" => mail::mark_read(app.clone(), st, chunk, true).await?,
                    _ => {}
                }
            }
            let n = ids.len() as i64;
            state
                .db
                .call(move |c| {
                    c.execute(
                        "UPDATE fork_rules SET hits = hits + ?1 WHERE id = ?2",
                        params![n, rule_id],
                    )
                })
                .await?;
        }
        out.push(Applied {
            rule_id,
            action: rule.action.clone(),
            dest_folder: rule.dest_folder.clone(),
            account_id,
            from_role: role,
            count: ms.len(),
            sample_subjects: ms.iter().take(3).map(|m| m.subject.clone()).collect(),
        });
    }
    Ok(out)
}

/// Hook from the sync engine: new inbox mail goes through the rules at once.
pub fn on_new_inbox(app: &AppHandle, ids: Vec<i64>) {
    if ids.is_empty() {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        match apply(&app, Some(ids), None, vec!["inbox".into()], false).await {
            Ok(done) if !done.is_empty() => {
                let n: usize = done.iter().map(|a| a.count).sum();
                tracing::info!("rules: filed {n} new message(s)");
            }
            Ok(_) => {}
            Err(e) => tracing::warn!("rules: {e}"),
        }
    });
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SenderRow {
    pub from_addr: String,
    pub from_name: Option<String>,
    pub account_id: String,
    pub count: i64,
    pub unread: i64,
    pub latest: i64,
    pub latest_subject: Option<String>,
    /// Sender offers List-Unsubscribe (newsletter / marketing).
    pub can_unsubscribe: bool,
    /// Newest message id from this sender — pass to `unsubscribe`.
    pub latest_message_id: i64,
    /// Messages from this sender already sitting in a junk folder.
    pub in_junk: i64,
    /// The user has written to this address (sent folder).
    pub replied: bool,
    /// Id of the first rule that already matches this sender.
    pub rule_id: Option<i64>,
}

/// Inbox grouped by sender over the last `days`, biggest first.
pub fn triage(
    c: &Connection,
    account: Option<&str>,
    days: i64,
    limit: i64,
) -> rusqlite::Result<Vec<SenderRow>> {
    let since = chrono::Utc::now().timestamp() - days * 86_400;
    let mut st = c.prepare(
        "SELECT lower(m.from_addr) AS a, max(m.from_name), m.account_id, count(*),
                sum(m.is_read = 0), max(m.date),
                max(m.list_unsubscribe IS NOT NULL), max(m.id)
           FROM messages m JOIN folders f ON f.id = m.folder_id
          WHERE f.role = 'inbox' AND m.date >= ?1 AND m.from_addr IS NOT NULL
            AND (?2 IS NULL OR m.account_id = ?2)
          GROUP BY a, m.account_id
          ORDER BY count(*) DESC, max(m.date) DESC
          LIMIT ?3",
    )?;
    let base = st
        .query_map(params![since, account, limit], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, i64>(6)? != 0,
                r.get::<_, i64>(7)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let rules = list(c)?;
    let mut out = Vec::with_capacity(base.len());
    for (addr, name, account_id, count, unread, latest, can_unsub, latest_id) in base {
        let latest_subject: Option<String> = c
            .query_row(
                "SELECT subject FROM messages WHERE id = ?1",
                [latest_id],
                |r| r.get(0),
            )
            .ok();
        let in_junk: i64 = c.query_row(
            "SELECT count(*) FROM messages m JOIN folders f ON f.id = m.folder_id
              WHERE f.role = 'junk' AND lower(m.from_addr) = ?1",
            [&addr],
            |r| r.get(0),
        )?;
        let replied: bool = c.query_row(
            "SELECT EXISTS(SELECT 1 FROM messages m JOIN folders f ON f.id = m.folder_id
              WHERE f.role = 'sent' AND m.account_id = ?1 AND lower(m.to_addrs) LIKE ?2)",
            params![account_id, format!("%\"addr\":\"{addr}\"%")],
            |r| r.get(0),
        )?;
        let cand = Candidate {
            id: latest_id,
            account_id: account_id.clone(),
            from_addr: addr.clone(),
            to_addrs: String::new(),
            subject: latest_subject.clone().unwrap_or_default(),
            replied,
            role: "inbox".into(),
        };
        let rule_id = rules.iter().find(|r| matches(r, &cand)).map(|r| r.id);
        out.push(SenderRow {
            from_addr: addr,
            from_name: name,
            account_id,
            count,
            unread,
            latest,
            latest_subject,
            can_unsubscribe: can_unsub,
            latest_message_id: latest_id,
            in_junk,
            replied,
            rule_id,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(field: &str, pattern: &str, account: Option<&str>) -> Rule {
        Rule {
            id: 1,
            account_id: account.map(str::to_string),
            field: field.into(),
            pattern: pattern.into(),
            action: "junk".into(),
            dest_folder: None,
            note: None,
            hits: 0,
            priority: 10,
            and_subject: None,
        }
    }

    fn msg(from: &str, to: &str, subject: &str) -> Candidate {
        Candidate {
            id: 1,
            account_id: "a".into(),
            from_addr: from.into(),
            to_addrs: to.into(),
            subject: subject.into(),
            replied: false,
            role: "inbox".into(),
        }
    }

    #[test]
    fn matching() {
        let m = msg(
            "News@Mail.Venice.ai",
            r#"[{"addr":"spam@example.com"}]"#,
            "50% off Yearly",
        );
        assert!(matches(&rule("from", "news@mail.venice.ai", None), &m));
        assert!(matches(&rule("domain", "venice.ai", None), &m));
        assert!(!matches(&rule("domain", "ice.ai", None), &m));
        assert!(matches(&rule("to", "spam@example.com", None), &m));
        assert!(matches(&rule("subject", "50% off", None), &m));
        assert!(!matches(
            &rule("from", "news@mail.venice.ai", Some("b")),
            &m
        ));
    }

    #[test]
    fn alternatives_and_subject_condition() {
        let m = msg("rechnung@amazon.de", "", "Ihre Rechnung zu Bestellung 123");
        let mut r = rule("domain", "ebay.de|amazon.de", None);
        assert!(matches(&r, &m));
        r.and_subject = Some("rechnung|invoice".into());
        assert!(matches(&r, &m));
        r.and_subject = Some("versand".into());
        assert!(!matches(&r, &m));
    }

    #[test]
    fn replied_threads() {
        let mut m = msg("a@b.de", "", "Re: Angebot");
        let r = rule("replied", "", None);
        assert!(!matches(&r, &m));
        m.replied = true;
        assert!(matches(&r, &m));
    }

    #[test]
    fn validation() {
        assert!(validate("from", "move", Some("Rechnungen"), "x@y.de").is_ok());
        assert!(validate("from", "move", None, "x@y.de").is_err());
        assert!(validate("body", "junk", None, "x").is_err());
        assert!(validate("from", "junk", None, " ").is_err());
        assert!(validate("replied", "move", Some("Privat/Unterhaltungen"), "").is_ok());
    }

    #[test]
    fn pattern_normalised() {
        assert_eq!(norm(" A.de | |B.com "), "a.de|b.com");
    }
}
