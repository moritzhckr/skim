//! Fork: filing rules + inbox triage for routine mail work.
//!
//! Rules live in an own table (`fork_rules`, created on start — not an upstream
//! migration, so upstream migration numbers never collide). A rule matches a
//! message by sender, domain, recipient or subject and then moves it into a
//! folder (created on first use), marks it junk, archives, deletes or marks it
//! read. New inbox mail runs through the rules as it arrives; `apply` runs
//! them over what is already there.

use crate::commands::mail;
use crate::db::Db;
use crate::error::{Result, SkimError};
use crate::state::AppState;
use rusqlite::{params, Connection};
use serde::Serialize;
use std::collections::BTreeMap;
use tauri::{AppHandle, Manager};

pub const FIELDS: &[&str] = &["from", "domain", "to", "subject"];
pub const ACTIONS: &[&str] = &["move", "junk", "archive", "delete", "read"];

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
        )
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    pub id: i64,
    /// `None` = every account.
    pub account_id: Option<String>,
    pub field: String,
    pub pattern: String,
    pub action: String,
    pub dest_folder: Option<String>,
    pub note: Option<String>,
    pub hits: i64,
}

pub fn list(c: &Connection) -> rusqlite::Result<Vec<Rule>> {
    let mut st = c.prepare(
        "SELECT id, account_id, field, pattern, action, dest_folder, note, hits
           FROM fork_rules ORDER BY id",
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
    if pattern.trim().is_empty() {
        return Err(SkimError::other("rules", "pattern is empty"));
    }
    Ok(())
}

pub fn insert(
    c: &Connection,
    account_id: Option<&str>,
    field: &str,
    pattern: &str,
    action: &str,
    dest: Option<&str>,
    note: Option<&str>,
) -> rusqlite::Result<i64> {
    c.execute(
        "INSERT INTO fork_rules (account_id, field, pattern, action, dest_folder, note, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, strftime('%s','now'))",
        params![
            account_id,
            field,
            pattern.trim().to_lowercase(),
            action,
            dest.map(str::trim),
            note
        ],
    )?;
    Ok(c.last_insert_rowid())
}

/// The bits of a message a rule looks at.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub id: i64,
    pub account_id: String,
    pub from_addr: String,
    pub to_addrs: String,
    pub subject: String,
}

pub fn matches(rule: &Rule, m: &Candidate) -> bool {
    if rule.account_id.as_ref().is_some_and(|a| *a != m.account_id) {
        return false;
    }
    let p = rule.pattern.as_str();
    let from = m.from_addr.to_lowercase();
    match rule.field.as_str() {
        "from" => from == p,
        "domain" => from.ends_with(&format!("@{p}")) || from.ends_with(&format!(".{p}")),
        "to" => m.to_addrs.to_lowercase().contains(p),
        "subject" => m.subject.to_lowercase().contains(p),
        _ => false,
    }
}

fn candidates(
    c: &Connection,
    ids: Option<&[i64]>,
    account: Option<&str>,
) -> rusqlite::Result<Vec<Candidate>> {
    // Rules only ever look at mail still sitting in an inbox: once filed, the
    // user (or a rule) has decided, and re-filing it would fight them.
    let mut sql = String::from(
        "SELECT m.id, m.account_id, COALESCE(m.from_addr,''), COALESCE(m.to_addrs,'') || COALESCE(m.cc_addrs,''),
                COALESCE(m.subject,'')
           FROM messages m JOIN folders f ON f.id = m.folder_id
          WHERE f.role = 'inbox'",
    );
    if let Some(ids) = ids {
        let list: Vec<String> = ids.iter().map(i64::to_string).collect();
        sql.push_str(&format!(" AND m.id IN ({})", list.join(",")));
    }
    let mut st = c.prepare(&sql)?;
    let rows = st.query_map([], |r| {
        Ok(Candidate {
            id: r.get(0)?,
            account_id: r.get(1)?,
            from_addr: r.get(2)?,
            to_addrs: r.get(3)?,
            subject: r.get(4)?,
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
    pub count: usize,
    pub sample_subjects: Vec<String>,
}

/// Run the rules over inbox mail (all of it, or `ids`). First matching rule
/// wins. `dry_run` only reports.
pub async fn apply(
    app: &AppHandle,
    ids: Option<Vec<i64>>,
    account: Option<String>,
    dry_run: bool,
) -> Result<Vec<Applied>> {
    let state = app.state::<AppState>();
    let (rules, msgs) = state
        .db
        .call(move |c| Ok((list(c)?, candidates(c, ids.as_deref(), account.as_deref())?)))
        .await?;
    if rules.is_empty() {
        return Ok(vec![]);
    }
    // (rule id, account) → messages; IMAP moves are per account.
    let mut groups: BTreeMap<(i64, String), Vec<Candidate>> = BTreeMap::new();
    for m in msgs {
        if let Some(r) = rules.iter().find(|r| matches(r, &m)) {
            groups
                .entry((r.id, m.account_id.clone()))
                .or_default()
                .push(m);
        }
    }
    let mut out = Vec::new();
    for ((rule_id, account_id), ms) in groups {
        let rule = rules
            .iter()
            .find(|r| r.id == rule_id)
            .expect("grouped by existing rule");
        let ids: Vec<i64> = ms.iter().map(|m| m.id).collect();
        if !dry_run {
            let st = app.state::<AppState>();
            match rule.action.as_str() {
                "move" => {
                    mail::move_messages(
                        app.clone(),
                        st,
                        ids.clone(),
                        None,
                        rule.dest_folder.clone(),
                    )
                    .await?
                }
                "junk" => mail::report_spam(app.clone(), st, ids.clone()).await?,
                "archive" => mail::archive_messages(app.clone(), st, ids.clone()).await?,
                "delete" => mail::delete_messages(app.clone(), st, ids.clone()).await?,
                "read" => mail::mark_read(app.clone(), st, ids.clone(), true).await?,
                _ => continue,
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
        match apply(&app, Some(ids), None, false).await {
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
        }
    }

    fn msg(from: &str, to: &str, subject: &str) -> Candidate {
        Candidate {
            id: 1,
            account_id: "a".into(),
            from_addr: from.into(),
            to_addrs: to.into(),
            subject: subject.into(),
        }
    }

    #[test]
    fn matching() {
        let m = msg(
            "News@Mail.Venice.ai",
            r#"[{"addr":"spam@mrtzhckr.de"}]"#,
            "50% off Yearly",
        );
        assert!(matches(&rule("from", "news@mail.venice.ai", None), &m));
        assert!(matches(&rule("domain", "venice.ai", None), &m));
        assert!(!matches(&rule("domain", "ice.ai", None), &m));
        assert!(matches(&rule("to", "spam@mrtzhckr.de", None), &m));
        assert!(matches(&rule("subject", "50% off", None), &m));
        assert!(!matches(
            &rule("from", "news@mail.venice.ai", Some("b")),
            &m
        ));
    }

    #[test]
    fn validation() {
        assert!(validate("from", "move", Some("Rechnungen"), "x@y.de").is_ok());
        assert!(validate("from", "move", None, "x@y.de").is_err());
        assert!(validate("body", "junk", None, "x").is_err());
        assert!(validate("from", "junk", None, " ").is_err());
    }
}
