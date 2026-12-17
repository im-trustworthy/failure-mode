# Dashboard workspaces and access

The dashboard has two workspaces, and what a person can open is decided by the scopes on their API key. The dashboard does not have a permission system of its own. The server enforces every rule on this page.

## Two workspaces

**Operator** is one screen, Run health:

- A plain-language card per run: what happened, the impact, and a suggested next step.
- Actions: Send to Engineering, Copy prompt for my agent (Silent failure cards only), Confirm Failure, This Was Expected. Send to Engineering saves the run with a note and opens or reopens a row in the Engineering Inbox. The first note on a run also alerts Engineering through the alert channels that are set up, and the person is told whether the alert arrived. On a run that passed its checks the button is named Report a problem.
- This Was Expected records that the flag was wrong. With an Operator key that is all it does: the note is saved, no rule is created, and the card says "Saved. This key cannot stop the pattern from being flagged again; an engineer can do that from the run or the Inbox." With an Engineering or Admin key, or on a companion with no keys, it also creates a rule that quiets that type of failure on that agent and that tool from then on, for everyone who reads that department. The Expected button on a Slack alert saves the note only, because anyone who can see the channel can press it. Findings of critical severity are not quieted, each rule is written to the audit log, and an Engineering key can list and delete the rules (`GET /v1/suppressions`, `DELETE /v1/suppressions/{id}`).
- No traces, fleet, audit, settings, or access screens. Machine names and the critic provider are not shown. When FailureMode itself has a problem, an operator sees the notice and is told to ask Engineering, who can open System status.

**Engineering** is the console:

- Inbox: repeat failures grouped by fingerprint, with the notes operators sent, search, filters, sorting, suggested groups for the same failure on more than one agent, Linear export, a prompt for a coding agent, and quieting a known pattern
- Runs: the trace workbench
- Fleet: agents and mission contracts
- Audit: the hash chain
- Redaction: company-specific scrub rules
- Settings: System status, Slack and Send Test Alert, Linear, database. On a companion, also Recording, where capture is paused and resumed
- Access: grant and revoke keys (admin only)

A companion that runs with no hub and no API keys shows one combined workspace instead: Run health, Inbox, Run details, Setup guides, Agents, Redaction and Settings. Send to Engineering is named Flag for follow-up there, because the note stays on that computer.

Otherwise the switch between the two workspaces is at the top of the sidebar. A key with operator access only never sees the switch. A key with neither operator nor engineering access (ingest or sync only) gets a short explanation instead of a dashboard.

## Grants

Scopes on an API key are `ingest`, `sync`, `operator`, `engineer`, and `admin`. `engineer` includes operator reports. `admin` includes everything.

| Grant | What it opens |
| --- | --- |
| Operator | Run health for one department. No traces, machine names, or tool inputs. |
| Engineering | Inbox, traces, fleet, and audit. Includes operator reports. |
| Admin | Grant and revoke access. Includes everything above. |
| Ingest / Sync | Machines only. No dashboard. |

A department on the key limits it to that department's runs, reports, replay fixtures, issues, contracts, feedback, audit entries and keys. A key with no department can see every department, so leave it blank only for someone who should. A department-scoped admin can grant keys only inside their own department. Integration settings and company scrub rules apply to every department. A department-scoped Engineering key can read which integrations are set up, as yes or no, and only an Admin key can read the scrub rules. Only a key with no department can change either.

Keys are created, listed, and revoked on the Access screen or through `POST`, `GET`, and `DELETE /v1/keys`. The server stores a hash. The plaintext key is shown once, when it is created.

`GET /v1/session` returns the caller's actor, department, and scopes. It does not return key material. The dashboard uses it to decide which workspace and sections to show.

## What the server enforces

Hiding a menu item is not access control, so the routes check scopes themselves.

These require `engineer`:

- Fleet summary
- Mission contracts
- Issue inbox
- Integration settings

`GET /v1/runs` and `GET /v1/runs/{id}` accept an operator key, with a reduced payload:

- Spans, tool payloads, attributes, and the mission override are removed.
- Host name, failure taxonomy, scrub counts and categories, and critic detail are removed.
- The coverage figures, which say how much of the run was checked, remain.
- The operator report and feedback remain.

`GET /healthz` needs no key. On a hub it tells a caller without a valid key only the status and the mode, and leaves every other field blank. A caller with a valid key also gets the version, whether sync is on, the critic provider's name, queue figures, and FailureMode's own problem list with the technical detail removed. The dashboard page itself also loads without a key and shows nothing until one is entered.

A key with a department does not get hub-wide figures. `GET /v1/storage/stats` answers `403`, because the database figures cover every department, and the Settings page says so in place of the figures. `GET /metrics` returns that department's run, scrub and open-issue figures and leaves out the storage and queue figures.

## Local mode

`failuremode local` runs without authentication by default, and the caller is treated as an admin. One person on one machine is both audiences. That includes any other program running on the same computer: it can read runs, change contracts and settings, and pause recording. Requests from a browser origin other than loopback or the configured `--dashboard-url` are refused with `403 Forbidden`. So are requests addressed to a host name that is not loopback, an IP address, or listed with `--allowed-host` (or `FAILUREMODE_ALLOWED_HOSTS`); add the name there if agents reach the companion through one, such as `host.docker.internal`.

## Browser storage

- The API key is kept in `sessionStorage` for the tab.
- Theme (`failuremode_theme`), workspace (`failuremode_audience`), and sidebar state (`failuremode_sidebar_collapsed`) are kept in `localStorage`.
