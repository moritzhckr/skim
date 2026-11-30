# Fork: Skim + MCP

Fork von [nikserg/skim](https://github.com/nikserg/skim) (MIT). Ziel: Claude Code (bzw. jeder
MCP-Client) arbeitet **direkt** mit Skim (lesen, suchen, sortieren, Entwürfe, Senden, Konten anlegen),
statt dass Skim selbst per API-Key eine KI aufruft.

- Öffentlich: github.com/moritzhckr/skim (Fork); Arbeitskopie zusätzlich in einem privaten Gitea
- Upstream: `upstream` = github.com/nikserg/skim (Push gesperrt). Updates: `git fetch upstream && git merge upstream/main`
- Eigene Änderungen möglichst in neuen Dateien (`src-tauri/src/mcp/`), Eingriffe in Upstream-Code klein halten → Merges bleiben leicht.

## Architektur

```
Claude Code ──HTTP (Streamable HTTP, Bearer)──▶ 127.0.0.1:<port>/mcp
                                                  │  (im Skim-Prozess, tokio)
                                                  ▼
                                  bestehende commands::* mit AppHandle/AppState
                                  → SQLite (FTS5), pending_ops-Queue, Sync-Engines
```

- Server läuft **im Skim-Prozess** (Tray, Autostart) → ein einziger DB-Schreiber, alle Mutationen gehen
  durch dieselbe Offline-Queue wie die UI.
- Nur `127.0.0.1`, Bearer-Token (zufällig, in der Windows-Anmeldeinformationsverwaltung unter `Skim / mcp_token`),
  `Host`/`Origin`-Prüfung gegen DNS-Rebinding. Aus, bis in den Einstellungen aktiviert.
- Rust-SDK: `rmcp` (offizielles MCP-SDK) mit Streamable-HTTP-Server.
- Einbinden: `claude mcp add --transport http skim http://127.0.0.1:<port>/mcp --header "Authorization: Bearer <token>"`

## Tools (v1)

| Tool | Zweck | Basis |
|---|---|---|
| `list_accounts` | Konten + Ungelesen-Zähler + Sende-Richtlinie | accounts::list_accounts, inbox_unread_counts |
| `add_account` | IMAP/SMTP-Konto mit Passwort anlegen (Login wird geprüft) | accounts::add_account |
| `list_folders` | Ordner je Konto / unified | mail::list_folders, list_unified_folders |
| `list_threads` | Threads eines Ordners (Limit, nur ungelesen) | mail::list_threads, list_unified_threads |
| `search` | Volltextsuche (FTS5) | search::search_messages |
| `get_thread` | Thread mit Nachrichten als Klartext (HTML → Text), Anhänge als Liste | mail::get_thread, get_message_body |
| `mark_read` / `set_starred` / `archive` / `delete` / `move` | Sortieren | mail::* (optimistisch + Queue) |
| `create_draft` / `update_draft` | Neue Mail, Antwort, Weiterleitung | compose::* |
| `send_draft` | Senden nach Sende-Richtlinie des Kontos | compose::send_draft |
| `sync_now` | Abgleich anstoßen | mail::sync_now |

**Sende-Richtlinie pro Konto** (Setting `mcp_send_policy:<account_id>`):
- `drafts` – nur Entwürfe, `send_draft` wird abgelehnt
- `confirm` – **Standard**: Skim öffnet den Entwurf in einem Bestätigungsdialog, das Tool wartet auf Senden/Abbrechen
- `direct` – sofort senden (nur für ausdrücklich freigegebene Postfächer)

## Sicherheit

- Mailinhalte sind **nicht vertrauenswürdig** (Prompt-Injection). Tool-Ergebnisse kennzeichnen Mailtext als Daten;
  Senden ist durch die Richtlinie abgesichert, nicht durch das Modell.
- Keine Passwörter/Tokens in Tool-Ergebnissen oder Logs.
- Eingebaute KI (`ai/`) bleibt vorerst unangetastet, kann später raus.

## Stand

- [x] Fork + Gitea (2026-11-30)
- [x] Rust-Toolchain (rustup, stable MSVC), Build: `npm ci`, `npm run tauri build -- --bundles nsis`
      → `src-tauri/target/release/bundle/nsis/Skim_<ver>_x64-setup.exe` (erster Build ~17 min)
- [x] `src-tauri/src/mcp/`: Server, Auth, Lese-, Sortier-, Entwurfs- und Sende-Tools (Richtlinie je Konto;
      `confirm` = Skims Compose-Fenster öffnet sich, Nutzer drückt Senden)
- [x] Routine-Tools (`mcp/rules.rs`): `triage`, `unsubscribe`, `report_spam`, Regeln/Sperrliste
      (`add_rule`/`list_rules`/`delete_rule`/`apply_rules`), Tabelle `fork_rules` (eigene, keine Upstream-Migration);
      neue Inbox-Mails laufen beim Eintreffen durch die Regeln (1 Zeile Hook in `mail/sync.rs`)
- [x] UI: Hover-Schnellaktionen je Mailzeile (Markieren, Spam, Löschen) – `MessageRow.svelte`, `bulk.ts::rowAct`
- [x] Upstream-Updater aus (`FORK_BUILD` in `src/lib/stores/update.svelte.ts`, `createUpdaterArtifacts: false`)
- [ ] Offizielle Skim-Installation durch Fork ersetzen (gleiche `identifier` → Konten/Mails/Passwörter bleiben), vorher `skim.db` sichern
- [ ] Settings-UI (an/aus, Port, Token kopieren, Richtlinie je Konto) – bis dahin per Setting `mcp_send_policy:<account_id>`
- [ ] Eigener Update-Kanal (Gitea-Releases + eigener Signierschlüssel)

### Eingriffe in Upstream-Dateien (bei Merges beachten)

- `src-tauri/src/lib.rs`: `pub mod mcp;` + `mcp::start(app.handle());` in `setup`
- `src-tauri/src/mail/sync.rs`: `crate::mcp::rules::on_new_inbox(...)` bei neuen Inbox-Mails
- `src-tauri/Cargo.toml`: `rmcp`, `axum`; `tauri.conf.json`: `createUpdaterArtifacts: false`
- `src/lib/stores/update.svelte.ts`, `src/lib/bulk.ts` (angehängt), `src/components/MessageRow.svelte`
- `src/main.ts` (fork.css-Import, Route `#/read/<folder>/<thread>`), `src/lib/api.ts` (`openReadWindow`),
  `src/lib/stores/mail.svelte.ts` (`openStandalone`), `src-tauri/capabilities/default.json` (`read-*`),
  `src-tauri/src/lib.rs` (Command `mcp::window::fork_open_read_window`)
- Neue Dateien: `src/ReadRoot.svelte`, `src/styles/fork.css`, `src-tauri/src/mcp/{window,attachments}.rs`
