# The dagr run-state contract — v3

> **Status: v3 (2026-08-20), with v1/v2 read compatibility.** The v1 object
> model (§§1–8) remains valid; v2 added recursive projects, scope-correct gate
> placement, an orchestrator locator, and correlated operator messages. v3
> makes that message composer the only user-facing action and keeps old
> producer argv declarations inert. It is the union
> of the requirements produced by a field survey of existing orchestration
> surfaces and by first-hand study of real multi-agent sessions, and each
> item cites why it exists; the field-level encoding is the Schema v3
> section below, enforced by `dagr check` and exercised by
> [`samples/run.json`](samples/run.json)
> — which encodes the full reference scene (executed loop,
> typed futures, fan-in gate, live review) as data. Existing `"dagr": 1`
> documents remain accepted and need no migration; the run is simply their
> only project scope. `dagr` renders
> exactly this contract and nothing else: if a fact isn't in the contract,
> the renderer must not invent it.

## Design stance

`dagr` is a **representation kernel, not an enforcement kernel**. It carries
no fencing, no CAS, no capabilities, and no scheduler/action engine. The producer (a file
written by hand or an orchestrator) owns authority
and settlement. The contract's job is to make the true shape of the run
*expressible* — the two gaps found across every orchestration surface
studied (no task/attempt split, no dependency promotion) are
representation failures before they are enforcement failures.

Corollaries:

- The renderer is a pure function of `(contract state, width)`.
- Anything the producer did not assert is rendered as absent or `≈`/`!`
  tier — never silently upgraded.
- herdr identities (pane IDs, agent IDs) are **volatile locators recorded on
  attempts**, never node identity. Pane IDs do not survive workspace moves.

## Object model

### 0. Project — the recursive visual scope

The run is the implicit root project. Optional `projects[]` add named
recursive scopes with `id`, `title`, optional `parent`, `owner`, and `note`.
A task has at most one visual home through `task.project`; phases and
workstreams are not separate entities, just projects with a parent. A task
that affects two projects is not duplicated: it lives once, and its
dependency edges cross project boundaries visibly.

Project hierarchy answers “where is this shown?”; task dependencies answer
“what does this block?”. They are deliberately orthogonal. A cross-project
dependency never moves the task: it shows in the task's status, its `after`
line and its details, not as false visual containment. A project row is a fold arrow and a name: the rail into its
children hangs from the arrow, and the row summarizes attention in its
descendants. The arrow is a scope control, not a task-state glyph.

### 1. Task — the work item

Stable identity, independent of any attempt at it.

- `id` — producer-scoped stable ID (never a pane ID).
- `title`, `owner` (current), `kind` (impl / review / gate / question / …).
- `project` — optional visual home (§0); omitted means the run root.
- `state` — projection over its attempts: `queued · working · review ·
  blocked · done · failed · rejected · canceled · settled_unverified`.
- `deps` — see §3.
- `delivery` — optional, separate from `state`: what a finished task still
  needs and the proof of what it has. Every part is optional:
  `{"needs": "approval" | "merge" | "install", "merged": "<PR or commit>",
  "installed": "<version>"}`. See "Status words" below; dagr never infers
  delivery from anything else.
- `pr` — optional: the open pull request the task's work is in, `#<n>`
  or an `https://` URL; spaces around it are ignored. Rows and team lines
  show a short label until `delivery.merged` is set: `PR #n` for `#<n>` and
  for an `https://` URL whose path has `/pull/<n>` (then the end, `/`, `?`
  or `#`; n > 0), else `PR ↗` (an `http://` URL too). The details always
  give it in full.
- Why: universal gap #1. Without this, "the agent finished" and "this
  attempt finished" are the same sentence. A retry must not move a task
  backward; it opens a new attempt.

**Projection rules (normative).** Task state is a claim about the attempt
record, and `dagr check` holds the two together (E150):

| task state | requires of attempts |
|---|---|
| `queued` | no working attempt; latest attempt (if any) not `done`/`settled_unverified` (backward moves are E150) |
| `working` | at least one `working` attempt |
| `review` | at least one attempt (reviewing nothing is W210) |
| `blocked` | no shape constraint — blocks are external facts; name `unblock` (W205) |
| `done` | latest attempt `done` |
| `failed` | latest attempt `failed` — or `lost` (a dead pane fails the task) |
| `rejected` | latest attempt `rejected` |
| `canceled` | no attempt constraint — planned work was withdrawn; existing attempts remain history |
| `settled_unverified` | latest attempt `settled_unverified` |

Terminal task states: `done · failed · rejected · canceled · settled_unverified`.
`lost` is an **attempt** state only (the runtime vanished); a task whose
latest attempt is lost projects to `failed` or `blocked`, and the queue and
trace surface the lost attempt itself. When both a task state and a live
attempt state exist, `blocked`/`review` on the task **outrank** the
attempt's `working`/`queued` for display — a blocked task with a working
attempt is blocked first.

**Status words (normative).** Each task shows one of these:

| shown | when |
|---|---|
| `waits A, B` | queued, with an input (`deps` and `inputs` alike) not `done`; every such input is named |
| `unclaimed` | queued, can start, no assignment |
| `waits reply · <Role>` | the latest attempt has an `assignment` that no receipt accepts |
| `working · <Role>` | working, or queued with an accepted assignment |
| `waits review · <Role>` | state `review`; the role is the task's `owner` |
| `waits you` | state `review` owned by `owner` or `you`, a queued `question`, or `delivery.needs: "approval"` |
| `done` | state `done`; `done · waits merge` with `delivery.needs: "merge"` |
| `merged` | `done` with `delivery.merged`; `merged · waits install` with `delivery.needs: "install"` |
| `live` | `done` with `delivery.installed`, and `needs` not `merge` or `install` |
| `blocked`, `failed`, `canceled` | as the state says (`rejected` shows `failed`) |

`lost` and `unverified` keep their own words. `<Role>` is the `team` member
whose `agent` or `role` is the actor's name, else the member on the attempt's
locator pane, else the name itself. The mark in front of a task is its own:
`●` the work is finished (done, merged, live), `✻` working, `○` not finished
and not being worked, `■` blocked, `✗` failed, `×` canceled, `?` lost.
A task with `pr` and no `delivery.merged` shows `· PR #n` (or `· PR ↗`)
after its words, on its own row only (not on its tries). It is the first
part a narrow pane drops, together with the model column; the details keep
it.

### 2. Attempt — one try at a task

- `id` — `task·aN` style; attempts are **records, not a counter**.
- `cause` — why this attempt exists: `initial · sent_back(by, reason, ref) ·
  gate_failed(ref) · followup(ref, reason) · superseded(ref)`. The `↩` glyph
  and the focus card's cause chain render this verbatim. Causes point
  backward in time (E135/E136).
- `actor` — who/what ran it; plus `locator` — the volatile runtime address
  (herdr pane/agent ID) valid only while live, used for `[enter] focus`.
- `started_at`, `ended_at` — per-attempt timestamps. ETA, age, time-in-state,
  and rework-rate become queries, not regex over scrollback (the sessions
  studied all ended up hand-rolling duration analytics from timestamps
  retrofitted into prose).
- `outcome` + `evidence` — see §4.
- `assignment`, `receipts` — optional. `assignment` is the work as sent:
  `{"id", "version", "delivery_id", "recipient": {"session_id"}}`. It is
  accepted once `receipts[]` holds `{"accepts": true, "assignment_id",
  "version", "delivery_id", "recipient_session"}` with exactly those four
  values; a receipt for an earlier version or delivery does not count.
- `progress` — optional sub-node progress (`3/7 files`, free-text step): in
  one studied orchestrator session a 35-minute stall was invisible because
  "working" was one opaque state with no intra-node progress at all.
- Optional `chain_key` — chained content identity
  (hash over inputs + predecessor keys) so replay/resume tooling can join
  against the trace and "longest unchanged prefix" is computable by a client.

### 3. Dependencies, gates, promotion

- `deps` — list of task IDs. The status names every unfinished one, and the
  details list them all.
- **Readiness is derived, not authored.** A queued task renders `waits A, B`
  until every input is `done`; then `unclaimed`, until an assignment says who
  was given it (an `owner` alone is not one), or `waits you` when its kind is
  `question`. A canceled input remains unmet; cancel or redirect its
  dependents rather than treating withdrawal as success.
- **True sequential work uses `deps`.** For attempt-less siblings with the
  same dependency position, task declaration order is the display tiebreak.
- **Fan-in sets are first-class**: a gate waits on its `inputs` as well as
  its `deps`, and its status names every one still unfinished.
- **Gates are milestones, not lane children.** A gate with `project` is drawn
  at that project. Without one, its scope is the nearest project shared by
  all inputs; inputs from unrelated top-level projects place it at the run
  root. An input's attempt history never changes this placement. A gate row
  reads like any task: its own mark and status. A retry may follow an earlier
  attempt of the same gate, but a gate never inherits ownership from
  whichever input ran last.
- **Promotion is an event, not an inference**: the producer emits a
  `promoted` event naming the `task` when a fan-in completes (v1 carries
  the completing gate in `detail`; a typed `by_completion_of` field is a
  v2 candidate). Universal gap #2 of the field. Edge lighting on selection
  derives from the declared `inputs`/`deps`, which promotion events attest.

### 4. Outcome evidence

Every terminal outcome carries a tier — never merged into the state:

- `◆ verified` — mechanically checked (test run, git-provenance receipt:
  commit descends from recorded base SHA, on-branch, in-scope — cadence's
  check, generalized).
- `◇ reported` — the actor asserted it through a typed envelope
  (orc's `HERDR_ORC_RESULT` instinct). A missing/unparseable envelope is
  `settled_unverified`, a *distinct* terminal state, not a soft `done`.
- `≈ heuristic` — inferred (screen-classified, in herdr-loop's terms).
- `! asserted` — bare claim, no structure.

Why: the convergent instinct of three independent plugin authors (loop's
detection tiers, cadence's receipts, orc's envelope) — "the agent said done"
is not evidence. Pane survival and herdr's `done` (an unseen-ready
projection) are **never** success evidence.

### 5. Loop policies — typed, emitted, not inferred

- A task may carry `policy`, in exactly the Schema v1 vocabulary:
  `futures[]` (each `on: pass|fail`, optional `streak` — fires after N
  consecutive fails — an existing-task `ref` XOR a declared `node`,
  optional `after` chaining onto a sibling future node of the *same*
  policy, `loop_back` for return-to-sender stubs, `source` naming the rule
  that authored it) · `rounds_max` (declared round budget) · `gate_cmd`
  (opaque producer metadata; dagr never executes it).
- The renderer draws **dotted futures** (`├┄ ╰┄`, `⟲` loop-back stubs, `○`
  node stubs) *only* from declared policy. Stubs are earned only by
  working/blocked nodes — a queued or settled node shows no speculation.
  `≈` marks predicted attribution.

### 6. Liveness — first-class, not derived

Per live attempt:

- `prompt_acknowledged` — did the harness actually accept the last prompt
  (a studied session lost ~35 minutes to a prompt-delivery failure
  that looked identical to "working").
- `last_output_at` — staleness is renderable (`14m silent`).
- `queued_input` — composer lines typed but unsubmitted (a studied session
  was found with five lines sitting unsent).

herdr's event stream is a cache-invalidation signal for these hints, not a
work log; the contract state remains the producer's.

### 7. Human directives and decisions

Rejections, unblocks, answers, and rule changes are **entries with an author
and rationale** (`✗ operator "error paths untested"`), not chat prose. The
decisions log — the artifact operators of the studied sessions most wished
had been preserved — is a projection over these.

### 8. Event log (provenance)

Append-only `events`: attempt transitions, promotions, directives, with
timestamps and actors. Powers the focus-card provenance tail ("why does this
hold attention") and makes "why does a3 exist" answerable on screen.

### 9. Operator messages — contextual, durable, orchestrator-owned

`m` opens one editable composer targeted at the selected task/gate. dagr
ships three prompt starters—Use judgment, Get guidance, Snooze—but they are
only editable text plus a default authority. `Tab` changes starter and
`ctrl-t` changes authority independently:

- `recommend` / “return to me”: gather or think, then return a recommendation.
- `decide` / “may decide + continue”: the orchestrator may choose and proceed
  within the run's existing scope. It grants no broader authority.

The operator can freely add model names, reasoning levels, multi-agent or
independent-review instructions, or any other prose. dagr never interprets
it. The optional
file next to the run, `actions.json`, has this no-code shape:

```json
{
  "version": 1,
  "include_defaults": true,
  "actions": [
    {"id": "security-council", "label": "Security council",
     "prompt": "Ask two independent security reviewers and synthesize.",
     "authority": "recommend"}
  ]
}
```

Config version `1` is the supported shape. An id matching a built-in replaces
it; `include_defaults: false` starts from an empty set. The pane shows at most
nine starters and surfaces invalid/unsupported configuration in its banner
instead of silently changing behavior. Labels are capped at 80 bytes and each
editable prompt at 32 KiB.

The run declares `run.orchestrator {pane, agent}`. On Enter, dagr first
appends the immutable raw message to adjacent `messages.jsonl`, including
message id, run, task, document revision, chosen starter, authority, exact
text, and destination. Only then
does it call Herdr's native queued-input API (`agent.prompt`). Delivery or
failure is a second append-only record. A new journal is owner-only (`0600`
on Unix); it contains operator prose and should be treated as run data, not
committed casually. Reads are filtered by `run.id`, so sibling run files may
share the directory without showing each other's messages. Dagr enqueues one
addressed Herdr message and stops; it has no scheduler, daemon, supervisor,
cron service, lock service, or arbitrary subprocess execution path (the
`--alert-lead` lease is one small file, not a service).

The orchestrator correlates the eventual result by appending an event with
`message_id` (or `source_messages[]` when several messages informed it).
`message_resolved` requires a task, message id, and resolution detail;
ordinary `directive` events may also carry those correlations. The focus
card shows recorded/delivered/resolved state and the exact text, so a custom
instruction does not disappear after submission.

### 10. Legacy action data — readable and inert

V1/v2 documents may contain a top-level `actions` value. V3 accepts it as
opaque compatibility data but never validates, binds, expands, or executes
it. V3 producers omit it and use the §9 composer.

## Transport

A single JSON document read from a path; watch = mtime poll or
producer-touched signal file. Herdr is used only for locator hints, focus,
and queued operator messages; it never supplies task truth. Canonical sample:
[`samples/run.json`](samples/run.json). (Earlier design studies used a
legacy flat shape that predates this contract; it is not part of v1.)

## Schema v3 — field reference

Top level: `dagr` (int, `1|2|3`; producers should write `3`) ·
`run {id*, title, purpose, started_at, herdr_session, orchestrator {pane, agent}}` ·
`generated_at` (staleness anchor) · `projects[]` · `tasks[]*` · `events[]` ·
`team[]` · `actions` (opaque v1/v2 compatibility data, §10).
`run.purpose` says what the run is for in one or two plain lines (a line
break, `\n` or `\r\n`, separates them; at most 280 characters, not
counting line breaks).
All timestamps ISO-8601. Unknown fields are ignored (forward compat).
`*` = required.

**Project** — `id*` (unique) · `title*` · `parent` (another project id;
omit for a run-root child) · `owner` · `note` · `description` (one plain
sentence saying what this project or phase does). Parent edges must be acyclic.

**Task** — `id*` (unique, producer-scoped) · `title*` · `kind*`
(`impl|review|test|gate|question|docs|ship|…` — open set) · `owner` ·
`project` (visual home; omitted = run root) ·
`state*` (`queued|working|review|blocked|done|failed|rejected|
canceled|settled_unverified`) · `deps[]` (task ids) · `inputs[]` (gates: fan-in set,
defaults to `deps`) · `unblock` (blocked: who) · `note` · `criteria` · `policy` ·
`attempts[]` · `description` (one plain sentence saying what the assignment
does, "in plain words") · `delivery {needs: approval|merge|install, merged,
installed}` (§1) · `pr` (`#<digits>` or an `https://` URL; §1).

**Attempt** — `id*` (globally unique, `T·aN` style) · `n*` (1-based, unique
in task) · `cause {type: initial|sent_back|gate_failed|followup|superseded,
by, ref, reason}` (n>1 without cause is suspect) · `actor` · `model` ·
`locator {pane, agent}` (volatile, live only) · `state*` (`queued|working|
done|failed|rejected|settled_unverified|lost`) · `started_at`/`ended_at` ·
`outcome {result, evidence: verified|reported|heuristic|asserted, receipt,
reason}` (required when state is terminal; `result` must equal `state`;
missing `evidence` renders as `!`) · `progress {done, total, note}` ·
`liveness {prompt_acknowledged, last_output_at, queued_input}` ·
`chain_key` (optional chained content identity) · `assignment {id, version,
delivery_id, recipient {session_id}}` and `receipts[] {accepts,
assignment_id, version, delivery_id, recipient_session}` (§2).

**Policy** — `rounds_max` · `gate_cmd[]` (inert producer metadata) ·
`futures[]`. **Future** — `on* (pass|fail)` · `streak` (default 1) ·
exactly one of `ref` (existing task id → rendered `»`) or `node {id*,
title, actor, model, attribution: planned|predicted}` (rendered `○`, or
`⟲` with `loop_back: true`; `predicted` renders the `≈` prefix) · `after`
(chains onto another future node id) · `source` (rule provenance).

**Event** — `at*` · `type*` (`attempt_started|attempt_settled|promoted|
directive|message_resolved|note`) · `task`/`attempt` refs · `actor` · directives add
`verb (reject|unblock|answer|rule)` + `by` · `detail` · optional
`message_id` / `source_messages[]` correlations. `message_resolved` requires
`task`, `message_id`, and `detail`. Append-only,
ascending time.

**Team member** — `role*` (what this session does, e.g. `Lead`, `Writer`) ·
`agent` (agent name or id) · `pane` (Herdr pane id such as `w2:p3`; unique
in the team; omit for a session without a pane) · `goal` · `doing` (what
it is doing now) · `task` (id of a task in this run) · `worktree` ·
`branch` · `provider` · `session_id` · `external` (boolean). Only `role` is
required. All fields except `external` are strings.

The descriptive fields (`run.purpose`, `projects[].description`,
`tasks[].description`, `team`) are display text, never executed. They were
in use before the contract named them, so a wrong JSON type in them is a
specific finding (E190/E191/E194) rather than an E001 that loses the whole
document. `null` reads as absent. `dagr view` draws `run.purpose` under the
title as one reflowed paragraph, and each top-level project as a phase: one
section with its title, the counts of its tasks and its `description`.
Finished, canceled and not-started phases start folded. Runs without these
fields render as before.

When a run has `team`, `dagr view` draws a team section: who works on what (the
member's role and its tasks, else its `doing`, then `· PR #n` when every
task on the line has the same unmerged `pr`: `Writer on W2 · PR #42`; a
pane too narrow for it on a row drops it here too), then the idle
ones by name; a member's `goal` and `worktree · branch` are in the details of
its task. Live state matches `team[].pane` to Herdr's agent panes: over the
socket link on unix, and through a `herdr agent list` poller on Windows or
when the link is down. Without a match the record decides: a member whose role or agent is the
`actor` of a working attempt, or the `owner` of a working or review task with
no working attempt, counts as working. The view flags `⚠ record says working`
(the record says working, Herdr says idle or done) and `⚠ not in record` (Herdr
says working, the record has no working or review task for the member; never
for the orchestrator, the member on `run.orchestrator.pane`, else one whose
role contains the word "lead"). Like every Herdr hint, these never change task
state. A missing `branch` is read from git for the member's `worktree` (or
Herdr's folder for its pane), with a 0.8 s limit per call; a timed-out call
ends git, and on Windows also every process it started (the real git behind a
`git` launcher) through a job object where Windows allows one, otherwise only
the direct child. Over the socket link that folder comes from the session
snapshot and follows Herdr's `pane.updated` events.

**Manual Lead recovery.** Opt in with `run.herdr_session`, the literal
Herdr session name (up to 255 ASCII letters, numbers, dots, underscores or
hyphens, without a leading hyphen or the names `.` and `..`). Record exactly one
current team member with role `Lead` (case-insensitive) whose `agent` and
`pane` both equal `run.orchestrator` and whose pane identifies no other
member. Keep historical members without a pane once released. The current
Lead needs a `provider` of `codex` or `claude`, the verified native provider
`session_id` as a non-nil UUID in hyphenated form, and the absolute
`worktree` where it must be resumed. A Lead running outside Herdr sets
`external: true`: its recorded Herdr pane is a status pane and the Lead
must be checked directly and resumed in an external terminal. Otherwise
the recorded pane is the Lead's own pane.

The pane shows Resume independently of purpose; `R` opens the instructions.
Attach first and resume only after confirming the Lead process exited. dagr
derives text from the stored identities and executes none of the commands.
When only the Herdr identity is available, Resume shows attach and
withholds native recovery. If the Herdr identity is unavailable it prints
a warning without commands. Legacy team records still render and validate.

`dagr resume <run.json>` writes that plan to one reserved `RESUME.txt` beside
the record. It exits 0 when both paths are ready, 1 for incomplete metadata
or an invalid document, and 2 for usage or I/O. An interactive view writes it
on load and refreshes it when the record changes. It invalidates a previous
copy for the same source when metadata is removed or the record becomes
unreadable. A sidecar generated for a different filename or owned by
another writer is preserved. Recovery writers coordinate through a persistent
`.dagr-resume.lock` beside the record. If the disk copy cannot be written,
the pane marks it unavailable and still shows the recorded recovery steps.
Use one recoverable run record per directory.
When publishing a handover without a live view, regenerate the copy with
`dagr resume`. Snapshots and checks only read. Windows absolute drive and
UNC paths get PowerShell commands; POSIX absolute paths get POSIX shell
commands. Copy complete command lines from disk when they wrap in the pane.

**Alerts to the Lead (opt-in).** `dagr view --alert-lead` (or
`DAGR_ALERT_LEAD=1`) makes the view a read-only PM for the orchestrator. It
watches each team member with a pane that is not the orchestrator, plus each
working attempt whose `locator.pane` is not the orchestrator's, and tells
`run.orchestrator` when one of them:

- **stopped**: the record says working (no result) while Herdr says idle or
  done, for at least the grace (`--alert-grace SECS`, default 60);
- **silent**: the record says working, Herdr says working or unknown, and
  nothing moved for `--alert-silent SECS` (default 600). Activity is the
  latest of the attempt's `liveness.last_output_at`, its `started_at`,
  `ended_at` and events, and the last Herdr state change the view saw for
  that pane. A silence already alerted lasts until real activity after it,
  so a new view does not resend it; a view that has not yet watched for the
  silent time and has seen no activity does not count the silence as clear;
- **waiting**: Herdr says blocked for at least the grace;
- **out of step**: the `⚠ not in record` flag holds for at least the grace
  (`⚠ record says working` is the stopped alert, never a second one).

Ages use the wall clock, never `generated_at`, and only live Herdr state
counts: in the record-only fallback nothing is judged. Each alert is one
plain line starting `dagr alert`; alerts due together go as one message,
one message at a time, through the same channel as `m`. Before sending,
each alert is appended to the adjacent `messages.jsonl` as `alert_queued`
with `key` = `pane|task/attempt|condition|onset_ms`, followed by the usual
`message_delivered` / `message_delivery_failed` receipt. When an alerted
condition is seen clear, an `alert_cleared` line with the same key follows.
An alert counts as sent only once a message holding it was delivered (its
`alert_queued` id has a `message_delivered` receipt). The same unbroken
condition is delivered once, also across a restart of the view and across a
lease takeover (but see the edges below): a delivered alert whose key is
still open (no later `alert_cleared`) is not sent again, and the journal is
re-read just before each send. A view does not adopt an open entry older
than a clear it saw itself, also one it saw while waiting for the lease. A
clear counts against an entry only when it was seen more than 2 s after the
entry's onset: one view's Herdr read can trail another's by about a second,
so an earlier clear may be a stale read. Once a condition clears, its return
is a new alert. Alerts due together share one message of at most 32 KiB
(more go in the next message; a line over 1 KiB is cut). A failed delivery,
including a Herdr prompt call over 5 s, leaves its alerts undelivered: each
retries 30 s and 60 s later, then every 5 minutes, while its condition
lasts, and a restarted view re-sends it; the heading shows `alerts: N
undelivered (error)`. A clear drops a pending alert, and an alert backing
off never delays a new one, which goes in the next message. Only one
`--alert-lead` view per run sends: the holder of the run's alert lease, a
file beside `messages.jsonl` named `alerts-<16 hex digits>.lock`. The digits
are a hash of `run.id`, so sibling runs do not share a lease; the exact hash
is an implementation detail. Its content is one JSON object `{holder, pid,
run, heartbeat_ms}`; empty means free. Each lease step opens it, takes an OS
file lock for that step only, reads, decides and writes, so two views
starting at once never both win. The holder writes a new heartbeat every 2
s; a heartbeat older than 10 s is stale and another view may take the lease
over. The holder is told by its token, not by its pid, which may be reused.
A holder that finds the file locked by another view for 4 s after its last
renewal stops sending until it renews, and its heading says `alerts: waiting
for the lease`; 4 s plus the 5 s prompt limit stays under the 10 s timeout,
so a delivery it started still ends before another view can take over. A
clean exit empties the file, so the next view takes over at once, except
while a delivery is in flight: then the lease is kept until it goes stale.
After a run switch in the picker the receipt lands first; after a quit the
alert has no receipt and the next view sends it again. A view without the
lease draws and watches as usual (onsets and clears) but sends and journals
nothing, and its team heading says `alerts held by another view (pid N)`. A
view that takes the lease over continues from the journal: delivered open
alerts are not resent, undelivered ones are, and an open entry older than a
clear it saw is journaled as cleared and not adopted, so a return it saw
while waiting is sent. Known edges: a view that quits, or a holder that
hangs for over 10 s, while a delivery is in flight can have that alert sent
again by the view that takes over. A forward jump of the wall clock (sleep
or resume) can make a live holder look stale, so an alert in flight may be
sent twice. dagr views from before the lease ignore it and send as before. A
restarted view sends again an alert whose latest `alert_queued` entry has no
receipt: the receipt was not written, or the `message_delivered` receipt
names an older onset than a later `alert_queued` for the same condition. A
Herdr that accepts a prompt after the 5 s limit receives it again on the
retry.
Without `run.orchestrator` nothing is sent and the team heading says
`alerts: no orchestrator`; otherwise it shows `alerts on · N sent · last …`.
Delivery refuses any target other than the record's current orchestrator,
and no alert is about the orchestrator's own pane (`run.orchestrator.pane`,
the member whose agent is `run.orchestrator.agent`, or the Lead found by
role). Alerts never reach a worker, and the run file is never written.
`--snapshot` never sends.

The lease holder also marks working panes: while the team section shows a
member as working, its `team[].pane` label alternates between
`🔵 <task> · <label>` and `⚫ <task> · <label>` (the member's `task`, omitted
when it has none), through `herdr pane rename`. The previous label is restored
when the member stops and when the view quits, and a pane found with either
mark is cleaned when a holder starts. This is a Herdr display change only:
nothing is written to the run.

**v1/v2 migration:** none required for reading. Write `"dagr": 3` for new
documents. Add `run.orchestrator` to enable messages, and omit legacy
top-level `actions`; the pane never executes them in any readable version.

## dagr check — findings

Errors (exit 1): E001 not-a-document/parse · E100 version · E101 run.id ·
E102 tasks missing · E103 empty orchestrator locator · E104 duplicate/malformed
project · E105 unknown project parent · E106 project cycle · E107 task names
unknown project · E108 gate project excludes an input scope · E110/E130 duplicate task/attempt id · E111/E131
missing required fields · E112/E132 unknown state · E120/E121 dangling
dep/input · E122 dependency cycle over `deps` ∪ gate `inputs` (a run is
a DAG, and a fan-in override cannot smuggle a cycle past it) · E113 attempt id
colliding with a task id · E133/E134 bad cause type/ref · E135 cause
cycle · E136 cause referencing a later attempt (causes point backward in
time) · E140 terminal attempt without outcome · E141 result≠state ·
E142 unknown evidence tier · E150 task state contradicts attempt record
(the §1 projection table, exactly) · E160–E164 malformed futures (E162 covers
`after` outside the task's own policy and after-chain cycles; E164 covers
missing/colliding/duplicate future-node ids) · E170/E171 malformed/dangling
event · E172 event missing per-type required fields (subjects, directive verb/by) · E180 invalid timestamp (full ISO-8601 validation — calendar
ranges, offsets normalized to UTC; the renderer uses the same parser) ·
E181 attempt ends before it starts · E190 `team` is not an array · E191 team
member is not an object · E192 team member without a nonblank `role` · E193
team `task` names an unknown task · E194 a descriptive field (`run.purpose`,
a `description`, a team member field) is not a string · E195 team `pane` is
blank or terminal-unsafe · E196 `delivery` is not an object, a part of it is
not a nonblank string, or `needs` is not `approval|merge|install` · E197
`pr` is not a string or is blank.

Warnings (exit 0, or 1 with `--strict`): W100 no `generated_at` · W101
`run.purpose` over two lines or 280 characters (line breaks not counted) ·
W102 two team members share a `pane` · W103 control or bidi characters in
descriptive text (shown escaped, like titles; `run.purpose` may contain `\n`
or `\r\n` line breaks) · W201
outcome without evidence tier · W202 gate whose resolved fan-in set
(`inputs`, defaulting to `deps`) is empty · W203 settled attempt without
timestamps · W204 working attempt without locator · W205 blocked without
unblock owner · W206 n>1 without cause · W207 events out of order · W208
working attempt with no populated liveness field · W209 settled task
with an attempt still working (unfenced stale attempt) · W210 `review`
task with no attempts (reviewing nothing) · W211 `delivery` contradicts
itself (a merge still needed but proven, an install awaited without a merge
proof or already proven, or proof on a task that is not `done`) · W212
`pr` is neither `#<n>` (n > 0, so `#0` warns) nor an `https://` URL (it is
shown as `PR ↗`) · W213 incomplete Lead recovery in a run with
`run.herdr_session` present. W214 advises teams without `run.herdr_session`
to add recovery metadata in human-readable checks. Legacy `--strict` and
`--json` checks omit that advisory.

## Admission and display bounds

`dagr view`, `check`, `resume`, and `stats` reject sources over 16 MiB and documents
over 4,096 combined project/task/attempt/future items, 32,768 events or 256
team members.
Snapshot width is capped at 4,096 columns. Producer text is retained in the
parsed document; C0/C1 controls and terminal-active bidi controls are escaped
visibly only when text crosses the display boundary.

## Non-goals

- No authority: `dagr` never settles, fences, or retries anything.
- No inference of structure: no scraping scrollback, no deriving deps from
  text, no guessing attempt boundaries.
- No herdr-derived work state: herdr tells us *where* things are running and
  *whether pixels moved*, never *what is true*.
