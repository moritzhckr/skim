# Fork: Skim + MCP

Privater Fork von [nikserg/skim](https://github.com/nikserg/skim) (MIT). Ziel: Claude Code (bzw. jeder
MCP-Client) arbeitet **direkt** mit Skim (lesen, suchen, sortieren, Entwürfe, Senden, Konten anlegen),
statt dass Skim selbst per API-Key eine KI aufruft.

- Gitea: http://192.168.20.122:3000/mrtzhckr/skim (origin, privat)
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
- [ ] Rust-Toolchain, Build aus Quelle (`npm ci`, `npm run tauri build`)
- [ ] `src-tauri/src/mcp/`: Server, Auth, Read-Tools
- [ ] Mutations-Tools, Drafts, Sende-Richtlinie + Bestätigungsdialog
- [ ] Settings-UI (an/aus, Port, Token kopieren, Richtlinie je Konto)
- [ ] Eigener Installer, offizielle Skim-Installation ersetzen (Daten in `%APPDATA%\com.skim.app` bleiben)
- [ ] Auto-Updater auf eigenen Kanal umbiegen oder abschalten (sonst überschreibt Upstream-Update den Fork)
