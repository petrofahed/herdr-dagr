# herdr-dagr

Your agent swarm as a live DAG, in a [herdr](https://herdr.dev) pane.

> Fork of [aemrebarut/herdr-dagr](https://github.com/aemrebarut/herdr-dagr),
> with run purpose and phases, a team section and alerts to the Lead.
> Installs below fetch this fork.

[![the compact dagr cockpit at 72 columns: trace above a docked active-work inspector](assets/pane-cockpit.png)](https://raw.githubusercontent.com/petrofahed/herdr-dagr/main/assets/pane-cockpit.png)

> *Dagr* is the Norse personification of day: he rides across the sky once
> per cycle and illuminates everything below. Also, it's a DAG. With herdr's r.

## FAQ for humans

### What does this do?

It helps you manage and track agentic workflows involving 5+ agents or steps.

### How does it do it?

Your plan is a [DAG](https://en.wikipedia.org/wiki/Directed_acyclic_graph),
and your agents keep it current as they work. You watch it live in a pane,
and click any row to see who ran it, how long it took, and whether anyone
actually checked the result.

### What if I have more questions?

Ask your agent to read this README. Feeling lazy? Copy this prompt:

```
Read https://raw.githubusercontent.com/petrofahed/herdr-dagr/main/README.md
and tell me what it does and whether it fits the way I run agents.
```

### No more questions, how do I get this?

```sh
herdr plugin install petrofahed/herdr-dagr                            # prebuilt on released tags
npx skills add petrofahed/herdr-dagr --skill dagr-producer -g         # teach your agent to feed it
```

The last command is what makes the pane useful: it installs the producer
skill, which teaches your agent to write the run file. Nothing is written
into your agent unless you run it yourself.

Then open the pane from inside herdr:

```sh
herdr plugin action invoke open-dagr --plugin herdr-dagr
# Windows preview: invoke open-dagr-windows instead
```

There is one action per side (`open-dagr-right`, `-down`, `-up`,
`-left`), so bind the one you want to a key and it always opens there:
see [Install](#install).

---

# The long version

## The pain point

You kick off a multi-agent run and lose the plot in minutes. Run state
is a JSON file or a status block, so you end up asking the orchestrator
"where are we?" and trusting the answer. You can't see which attempt is
actually running, what got sent back and why, what a gate is waiting
on, or what a retry loop is about to spawn. And when an agent says
"done", nothing tells you whether anyone checked.

## What dagr does

- **Shows the whole run at a glance.** Every task, attempt, gate, and
  loop, one line per attempt, drawn like `git log --graph`.
- **Keeps large programs legible.** Recursive project rows are a fold arrow
  and a name, with their children's rail hanging from the arrow and their
  state tallied on the right, while dependencies remain free to cross
  projects.
- **Says one thing per task.** `waits A, B` · `unclaimed` · `waits reply` ·
  `working` · `waits review` · `waits you` · `done` · `merged` · `live` ·
  `blocked` · `failed` · `canceled`, with the role where someone holds it.
  `merged` and `live` appear only when the record carries the proof
  (CONTRACT.md, "Status words").
- **Keeps history honest.** A retry is a new row with a recorded cause
  (who sent it back, why). Nothing moves backward or repaints.
- **Separates "the agent said done" from "verified".** Every completion
  carries an evidence tier: `◆ verified · ◇ reported · ≈ heuristic ·
  ! asserted`.
- **Shows the future, marked as future.** Work a loop policy will emit
  is drawn in dotted ink, declared by the producer, never guessed by
  the renderer.
- **Keeps gates where they belong.** A local gate stays with its project; a
  gate joining workstreams moves to their shared project or the run root
  instead of hiding under one input lane.
- **Lets you steer from the pane.** One editable message goes to the
  orchestrator through Herdr. Three defaults—Use judgment, Get guidance,
  Snooze—stay flexible, and explicit authority says whether to return a
  recommendation or decide and continue.

It's terminal-native 256-color ANSI, a single Rust binary, no runtime
interpreter.

## How to use it

Install the producer skill into your agent. It teaches any agent to
write and maintain the run file:

```sh
npx skills add petrofahed/herdr-dagr --skill dagr-producer -g
```

For an agent without a skill system, paste the file into its
instructions instead. `dagr --skill` prints the copy bundled with your
binary, and [`skills/dagr-producer/SKILL.md`](skills/dagr-producer/SKILL.md)
is the same file here. Nothing is installed into your agent unless you
run that command yourself.

Then describe what your workflow should look like: review loops,
parallel lanes, gates, whatever you want. The agent maintains the run
file, the pane picks it up live, and you can iterate on the design with
them mid-run. The [selfrun demo](demos/selfrun/) is a run file produced
exactly this way, by an agent onboarded with only the skill.

## How it works

Your orchestrator (or any agent, onboarded with the shipped
[producer skill](skills/dagr-producer/SKILL.md)) maintains `run.json`
against [`CONTRACT.md`](CONTRACT.md). `dagr` watches
the file and draws it. It never writes run state; whoever produces the
data owns it. Operator messages are journaled next to the run, then queued
to the orchestrator; dagr never becomes a second workflow engine.

```mermaid
flowchart LR
    swarm["agent swarm<br/>(orchestrator + workers)"] -->|"writes run state<br/>(contract v3)"| run[("run.json")]
    run -->|"watches"| view["dagr view<br/>(herdr pane)"]
    run --> check["dagr check · dagr stats<br/>(lint / flow analytics)"]
    view -->|"contextual message<br/>+ explicit authority"| orch["orchestrator input queue<br/>(Herdr)"]
    orch -->|"normal orchestration tools"| swarm
    view -->|"append raw intent + receipt"| journal[("messages.jsonl")]
    swarm -->|"correlated resolution event"| run
```

The contract is the load-bearing part: it can express the task/attempt
split, recursive project scopes, dependency promotion, typed loop policies,
evidence tiers, operator-message correlation, and liveness. Anything that
wants to be drawn has to say what actually
happened, in a schema that can't blur "the agent said done" into
"done."

## The grammar in one screen

```
 ▾ 2 Gate schema                        1 working · 1 waiting · 2 done
 ├ ● L3  contract freeze                done
 ├ ● L4  gate schema                    done
 │ ╰↩● try 2 error paths untested       done
 ├ ✻ L5  renderer core                  working · Writer
 ╰ ○ G2  integration gate               waits L5
```

Indent means "belongs to": a group, then its tasks in dependency order, and a
retry under its task. The mark is the task's own: `●` the work is finished,
`✻` working, `○` not finished and not being worked, `■` blocked, `✗` failed,
`×` canceled. A gate is a project milestone, never a child of whichever input
ran last. Moving the cursor highlights the tasks the selected one takes from
and feeds. Projects recurse through foldable headers, and a cross-project
dependency does not duplicate the task.

In the live view only what is working moves: a working task's mark cycles
through `· ✢ ✶ ✻ ✽` in the working blue, and the fold arrow of every group
that holds working work alternates between that blue and its own grey. The
view redraws at that pace only while such a mark is on screen. `--snapshot`
draws one fixed frame with `✻`.

If a terminal font renders these unevenly, set `DAGR_WORKING_GLYPH=*` for the
single-cell ASCII working mark; it also turns the animation off.

## Layout

One responsive pane with a short selected-item dock below the graph:

- **Below ~146 columns** (the cockpit shown at the top): a full-width trace.
  tig's grammar.
- **At ~146 columns and up** (the sidecar shown below): trace left and a
  compact attention queue right. lazygit's grammar.

At either width, the dock names the selection on a titled rule (id, actor,
times) and lists what its row lacks: why it waits or is blocked, progress, the
note, proof, the model on a narrow pane, and what it comes after and unlocks.
Its text wraps. In the live view the dock takes at most a quarter
of the pane and says `↓ d shows the rest`; `d` shows everything about the
selection:

```
── L5r·a1 · l5-rev · since 15:24 · 38m ─────────────────────────────────
   progress 2/5 · defaults audit
   model opus5·max
   after L5d
   unlocks G2
```

**Header and phases.** Under the title are the start time, the running time,
the counts that are not zero (working, blocked), rework and ETA, then
`run.purpose` as one reflowed paragraph. Each top-level project is a phase:
one section with a fold arrow, its title and its counts, and its
`description` under the title. The current phase starts open. Finished,
canceled and not-started phases start folded; a not-started one still shows its
description and reads `not started · N waiting`. A header whose purpose takes
at most a third of the pane stays pinned while the graph scrolls; a taller one
scrolls with the graph, and the first row brings it back (`g` goes to the very
top; `k` or the wheel there scrolls further up when the purpose fills the
pane). With details open the purpose shows only when it fits whole. `p` hides
or shows the purpose and the phase descriptions, also while details are open.

**The row above the first phase.** `▾▾` opens every phase and `▸▸` closes
every phase (keys `e` and `c`). At the right, `[−]` and `[+]` (keys `-` and
`+` or `=`) step the detail level, which starts at *normal*:

- *less*: one entry per task, no phase descriptions, no `after` lines, no
  purpose, and the team as one line of counts.
- *normal*: the view described here.
- *more*: also the description of every open phase, finished and canceled ones
  included, `after` lines on every task with inputs, and each task's note.

The row stays on screen while the graph scrolls. The level is not remembered
across restarts.

A run that lists its `team` gets a team section: first who works on what
(`✻ Writer on A1`, or `Role: doing` for a member with no task, `■` and
`· blocked` for a blocked one), then `idle: …` naming the rest. A member's
goal, worktree and branch are in the details of its task. The state comes from
the member's `pane` in Herdr; without a live match the record decides.
`⚠ record says working` marks a member the record shows working while Herdr
says idle or done; `⚠ not in record` marks a pane Herdr shows working with no
working or review task for it (never the orchestrator: the member on
`run.orchestrator.pane`, else a role with the word "lead"). When a member
names no `branch`, dagr asks git for the branch of its worktree (or of the
folder Herdr reports), on its own thread, every ten seconds at most. Each git
call has a 0.8 s limit; a timed-out call ends git. On Windows, where `git` is
often a launcher, it also ends the real git and anything else git started,
through a job object where Windows allows one (otherwise only the direct
child). On unix the folder comes over the socket link: from Herdr's session
snapshot, then from its pane-updated events when a pane moves. At wide widths
the team is a panel under the attention queue; in the narrower cockpit it docks
above the inspector, takes at most a third of the pane, and shows counts
(`2 working · 1 idle`) when the names do not fit. It gives way to the detail
view and an open prompt. `t` hides or shows it. Runs without `team` render as
before and start no threads.

**Resume.** The pane shows recovery separately from the run purpose. Press
`R` to inspect it in a narrow or short pane. Attach to the named Herdr
session first and check the Lead. If the Lead is still running, or you
cannot confirm it exited, stop there. For a confirmed exit, use the recorded
worktree and the exact native `codex resume <UUID>` or
`claude --resume <UUID>` command. An external Lead's Herdr pane shows status
only. Check the Lead directly and recover it in an external terminal.

`dagr resume <run.json>` writes the same instructions to `RESUME.txt` beside
the record, so they are available with the pane closed. Use one recoverable
run record per directory. The interactive pane keeps that copy current;
`--snapshot` and `dagr check` only read. Incomplete metadata gives a warning
and withholds the native command. Follow the producer skill to record the
verified identities and refresh recovery after a handover.
[Producer skill](skills/dagr-producer/SKILL.md#record-manual-lead-recovery).

**Long text wraps.** dagr wraps text onto the next lines instead of cutting
it with `…`, so it reads in a narrow, tall pane (a 37-column Herdr side
column, say). Lines break at spaces; only a word wider than the line is
broken, never inside a wide character. Continuation lines start under their
field: a phase's counts under its title, a task's title under the title. This
covers the run title and figures, the purpose and phase descriptions, the team,
task titles and statuses and the inspector. Attention-queue entries wrap in full
while the whole right column (queue and team) fits the pane, and in a
`--snapshot`; when it would not fit, a label stops at three lines and a name
that does not fit beside its first line is cut, both with `…`. Also still cut:
an id too long for its row, parts of a very deep tree, a banner past five lines,
and the small map at the top of the details view (`d`), which shortens its
project path, ids and selected title to fit.

**One row per piece.** A task row is the rail, mark, id and title, with its
status and model in two columns on the right. Title, status and model each
wrap inside their own column. A status also says what the
state adds (`→ who unblocks it`, `12m silent`, `⚠ pane gone`). A working task
names its finished inputs on a dim `after …` line under the title. Notes,
criteria, estimates and evidence are in the details. Session names are not in
the tree: a status names the team role. At 75 columns or less the model leaves
the row for the details; below 28 the status moves under the title.

The key hints in the footer wrap onto more lines when they do not fit on one; a
narrower pane gets fewer of them, never a key without its label, and `?` lists
every key. In the sidecar a run with a team gets a right column of a third of
the pane (at least 48 columns).

Live team state comes from Herdr's socket link where it is connected (unix).
On Windows, and whenever the link is down, dagr runs `herdr agent list`
(`$HERDR_BIN_PATH`, else `herdr` on PATH) every 0.4 s with a 0.35 s limit
per call; inside a Herdr pane the CLI reaches the pane's own session, and
`--herdr-session NAME` names another. One failed read keeps the last states;
two in a row leave the team to the record, and the team heading says `team
from record only`. A fresh state reaches the screen in under a second.

`dagr view --alert-lead` (or `DAGR_ALERT_LEAD=1`) turns the view into a
read-only PM for the Lead. dagr sends one plain `dagr alert: …` line to
`run.orchestrator`, through the same Herdr channel as `m`, when a session
other than the orchestrator:

- stops without a result (record working, Herdr idle or done), waits for
  input (Herdr blocked), or stays out of step with the record, for at least
  `--alert-grace SECS` (default 60);
- goes silent: record working, Herdr working or unknown, and no activity
  for `--alert-silent SECS` (default 600). Activity is the attempt's
  `last_output_at`, `started_at`, `ended_at` and events, and any Herdr state
  change the view sees.

Each state change is delivered once, also across a restart and when several
views watch the run (see the edges below): alerts are journaled in
`messages.jsonl` first, and a condition seen clear is journaled too, so its
return is sent again. An alert counts as sent only once Herdr took it: a
failed delivery (a Herdr call over 5 s counts) retries 30 s and 60 s later,
then every 5 minutes, for as long as its condition lasts (a restarted view
sends it too), and the heading shows `alerts: N undelivered (error)`. A
failed alert never holds up a new one. Only one `--alert-lead` view per run
sends: the first one takes the run's alert lease (a `.lock` file beside
`messages.jsonl`) and renews it every 2 s. Another view keeps drawing and
watching, but sends and journals nothing; its team heading says `alerts held
by another view (pid N)`. When the holder quits, the next view takes over at
once; when it stops renewing for 10 s, the lease is stale and the next view
takes over. A view that takes over continues from the journal: it does not
resend delivered alerts, does send undelivered ones, and sends the return of
a condition it saw clear and come back while it waited (a clear seen within
2 s of an onset may be a late read, so it does not count). A holder that
cannot renew for 4 s stops sending; its heading then says `alerts: waiting
for the lease`. A view that switches runs during a delivery keeps the lease
until it goes stale, so its receipt lands first. Known edges: a view that
quits during a delivery leaves that alert without a receipt, and the next
view sends it again once the lease is stale (10 s); so can a holder that
hangs for over 10 s during a delivery. A forward jump of the wall clock
(sleep or resume) can make a live holder look stale, so an alert in flight
may be sent twice. dagr views from before the lease ignore it and send as
before. A restarted view can also send an alert again when its last journal
entry is still undelivered: a receipt that was not written, or a delivery
receipt that names an older onset than a later entry for the same condition.
A Herdr that takes a prompt after the 5 s limit gets it again on the retry.
Alerts judge only live Herdr state, never a worker is messaged, and the run
file is never written.
The team heading shows `alerts on · 2 sent · last 22:10 stopped f7274e`, or
`alerts: no orchestrator` when the run names none. Without the flag nothing
changes.

**Pane names flash while their agent works.** The same view, and only while it
holds the alert lease, renames each team pane whose member the team block
shows as working: the label alternates about once a second between
`🔵 T7 · <label>` and `⚫ T7 · <label>` (`T7` is the team entry's `task`;
without one just the dot). Both dots are two columns wide, so nothing shifts.
The exact label comes back as soon as the agent stops and when the view quits;
a pane that had no label is cleared again. If someone else renames a flashing
pane, that new label is the one kept. It uses `herdr pane list` once a tick,
then one `herdr pane rename` per working pane, all off the drawing path; a
tick is skipped, never queued, while Herdr is slow, and with nothing working
there are no calls after the
first `pane list`, which looks for marks left behind. A view that is killed (its pane closed) cannot restore:
the next view holding the lease takes either dot off when it starts. Outside
Herdr with no `--herdr-session`, without `--alert-lead` and in `--snapshot`,
no pane is renamed.

Press `d` for a focus-plus-context view of the selected node's
direct inputs and outputs; the complete detail body scrolls independently below
it. Press `d` or `esc` to return to the exact graph position.

At wide widths, the same graph and inspector gain a right-hand attention queue:

[![the wide dagr sidecar: trace and attention queue above the compact active-work inspector](assets/pane-sidecar.png)](https://raw.githubusercontent.com/petrofahed/herdr-dagr/main/assets/pane-sidecar.png)

Both PNGs are 2× mobile-friendly exports of real renderer output. The SVG
source captures live beside them and remain regenerable with
[`scripts/snapshot-svg.py`](scripts/snapshot-svg.py):

```sh
dagr view samples/run.json --snapshot --compact --width 150 --select L5r \
  | python3 scripts/snapshot-svg.py assets/pane-sidecar.svg
npx --yes sharp-cli@6.0.0 -i assets/pane-sidecar.svg -o assets --density 144 -f png
```

Change the width to `72` and the filename to `pane-cockpit` for the compact
pair. Rasterization is a maintainer-only documentation step, not a dagr runtime
dependency. SVG box-drawing cells use vector rails so browser font metrics
cannot open gaps that are absent in the terminal.

## Navigation

The basics: `j/k` move (`g/G` jump to the ends, `ctrl-d/u` half-page),
`tab` cycles the attention queue, `enter` focuses the selected
attempt's herdr pane, `d` opens its causal neighborhood and full scrollable
detail card, `m` opens the orchestrator message composer,
`e` and `c` open and close every phase, `-` and `+` step the detail level,
`r` reloads, `p` hides or shows the purpose and phase descriptions, `t` hides or
shows the team, `?` opens help,
and `q` quits. In the composer, `tab` cycles
Use judgment / Get guidance / Snooze, `ctrl-t` changes authority, and all
text remains editable. An adjacent `actions.json` can replace or add a few
prompt starters without code or onboarding. Model, reasoning, and multi-agent
requests remain ordinary text.

Big runs get noisy, so the tree folds and zooms. `←` folds the branch under
the cursor into its title line, which keeps the counts of what is inside, so
folding never buries an alarm. `→` unfolds, and on an open branch it zooms:
the subtree takes over the pane with a breadcrumb up top, and anything outside
that still needs eyes shows as a `+n need eyes outside` counter, so zooming
can't hide trouble either. `z` folds everything that has settled, in one press.
`esc` backs out of details, help, picker, search, and zoom before it ever
quits.

Finding things is quick too: `f` opens a file picker that lists your
recent runs first and scans nearby folders in the background, so
switching runs is a few keystrokes, not a filesystem crawl. `/` filters
rows by id, name, or agent as you type, `n/N` walk the matches, and `y`
copies the selected row id to your clipboard.

The mouse works too. A click selects a trace row or a queue item. A
double-click opens or closes what is under it (a phase its tasks, a task its
details), and a second one reverses it. One click is enough on a fold arrow and
on `▾▾`, `▸▸`, `[−]` and `[+]`. The mouse never zooms. Scroll to move the
cursor (or the open detail card), and drag across anything to select text,
which lands on your clipboard when you let go. The message action in the focus
card is clickable; Enter remains the deliberate submission step.
Legacy v1/v2 action data remains readable but has no key binding or execution
path.

## Install

```sh
herdr plugin install petrofahed/herdr-dagr   # checksum-verified prebuilt on released tags
herdr plugin action invoke open-dagr --plugin herdr-dagr
npx skills add petrofahed/herdr-dagr --skill dagr-producer -g   # teach your agent to feed it
```

Released revisions download a matching binary for Linux (x86-64 or ARM64) or
Windows x86-64. The installer checks the release's recorded commit as well as
its checksum, so a normal released install there needs no Rust or Cargo. On
macOS the installer builds from source with Cargo (macOS binaries are paused
until needed). An unreleased or locally changed ref builds from source instead
of silently downloading older code.

Windows support follows Herdr's current preview boundary. Use the
`open-dagr-windows` action (or the side-specific `-down-windows`,
`-up-windows`, `-left-windows`, and `-right-windows` ids). Rendering,
navigation, folding, search, and orchestrator messages use the Windows
binary and Herdr CLI transport. The team section's live state also works on
Windows, through a `herdr agent list` poller. Herdr's
live pane-liveness overlay on attempts and the Enter-to-focus link currently
use Unix sockets, so those two conveniences are unavailable on Windows until
Herdr exposes an equivalent named-pipe link.

Or from a clone, `herdr plugin link .` at the repo root.

Installing the plugin gives you the pane. The skill is what gives you
something to draw, and it is a separate opt-in command: nothing writes
into your agent's config on your behalf. See
[How to use it](#how-to-use-it).

Bind it to a key in `~/.config/herdr/config.toml`:

```toml
[[keys.command]]
key = "prefix+d"
type = "plugin_action"
command = "herdr-dagr.open-dagr"
description = "open dagr run DAG in split"
```

That opens it to the right. Want it somewhere else? Bind
`open-dagr-down`, `open-dagr-up`, `open-dagr-left`, or
`open-dagr-right` instead, one key per side. On Windows, bind the matching
ids suffixed with `-windows` (for example, `open-dagr-right-windows`).

Or standalone, without herdr:

```sh
cargo build --release --locked
export PATH="$PWD/target/release:$PATH"   # demo docs assume dagr on PATH
export DAGR_RUN=samples/run.json
dagr view                             # interactive; --snapshot for capture
dagr check samples/run.json --strict
dagr stats samples/run.json
dagr --skill                          # the producer skill, as shipped
```

Cargo is required only when building from source.

## Repo layout

- [`CONTRACT.md`](CONTRACT.md): contract v3 (v1/v2 remain readable), including
  recursive projects, scope-correct gates, and correlated operator messages.
- [`src/`](src/): the `dagr` binary (Rust; serde + crossterm +
  unicode-width). `dagr check` lints a run file against the contract
  (`--json` for machine output, `--strict` to fail on warnings);
  `dagr view` is the pane (interactive watch mode, `--snapshot` for CI
  capture); `dagr resume` writes a manual recovery guide; `dagr stats` reports flow analytics (age, WIP, rework,
  critical path, naive ETA) over per-attempt timestamps.
- [`herdr-plugin.toml`](herdr-plugin.toml): the plugin manifest.
- [`samples/run.json`](samples/run.json): canonical contract v1 sample.
  [`samples/states.json`](samples/states.json): the whole state machine
  as data (every task/attempt state, all four evidence tiers), the
  renderer's regression fixture.
- [`demos/`](demos/): `selfrun/` (this repo's own development as a run
  file, produced by an agent onboarded with only the producer skill).
- [`skills/dagr-producer/`](skills/dagr-producer/SKILL.md): the skill
  that teaches any agent to set up and maintain a run graph against the
  contract, looping on `dagr check` for feedback. Install it with
  `npx skills add petrofahed/herdr-dagr --skill dagr-producer -g`, or
  print the bundled copy with `dagr --skill`. Its `examples/` are held
  strict-clean by the test suite.
- [`assets/`](assets/): mobile-friendly README PNGs and their SVG source
  captures, generated from `samples/run.json` by
  [`scripts/snapshot-svg.py`](scripts/snapshot-svg.py).

## Status

**v0.4.8** (this fork). The Resume section shows which Herdr session to attach to and how to resume the Lead in Codex or Claude after confirming it exited. `dagr resume <run.json>` writes the recovery steps to `RESUME.txt` beside the run record.

**v0.4.7** (this fork). A task can name the open pull request its work is in, with the optional `tasks[].pr` (`#42` or an `https://` URL). The view shows `PR #n` after the row's status words and on the team line of the member working on that task, and the full value in the details; a URL without `/pull/<n>` shows `PR ↗`. A narrow pane drops it first. Once `delivery.merged` is set, the row says merged instead. `dagr check` adds E197 (`pr` not a nonblank string) and W212 (neither `#digits` nor an `https://` URL).

**v0.4.6** (this fork). The live view is easier to read: one row per task with its own mark and status word, phases as sections that fold, a toolbar with three detail levels, a short details dock, a shorter team list, movement on working tasks, and a double-click to open or close. Inside Herdr, a view started with `--alert-lead` (or `DAGR_ALERT_LEAD=1`) also flashes a mark on the panes of working team members; the shipped open scripts do not pass `--alert-lead`. The contract adds the optional `tasks[].delivery`, `attempts[].assignment` and `attempts[].receipts`; `merged` and `live` appear only with delivery proof. A queued task with nothing to wait for that names only an `owner` or an attempt `actor` now reads `unclaimed` instead of `ready` (a `question` reads `waits you`). A record that already used `tasks[].delivery` for something else can now fail `dagr check` with E196: when it is not an object, or its `needs`, `merged` or `installed` has another form. The Windows installer can now install a release binary over an existing `dagr.exe`; before, it stopped with an error.

**v0.4.5** (this fork). Releases no longer include macOS binaries; on macOS the installer builds from source with Cargo. Without Cargo, it says that no prebuilt binary is published for the platform and points to https://rustup.rs.

**v0.4.4** (this fork). Test-only: the alert lease tests no longer fail now and then on Linux, where a child process started by another test briefly kept the lease file locked. The program is the same as v0.4.3.

**v0.4.3** (this fork). Several `--alert-lead` views of one run share the alerts through a lease file beside `messages.jsonl`: one view sends, the others wait (`alerts held by another view (pid N)`) and take over when it stops, so the Lead gets each alert once. The team panel ends a timed-out git call and, on Windows, the real git behind a launcher and its children; on unix each pane's folder comes over the socket link again. The footer key hints wrap onto more lines instead of shrinking, and `⟂ herdr` also lights when the `--herdr-session` CLI poll reads Herdr (on Windows the socket link does not run). Text is measured and wrapped by grapheme cluster: a ZWJ family emoji such as 👨‍👩‍👧 counts 2 columns, matching Herdr's grapheme-joining terminal; a terminal that does not join ZWJ sequences may draw it wider.

**v0.4.2** (this fork). The Windows installer checks the release checksum and unpacks the archive with .NET instead of `Get-FileHash` and `Expand-Archive`, so `herdr plugin install` and `update` also work when Herdr runs inside PowerShell 7, whose module path Windows PowerShell 5.1 would otherwise inherit.

**v0.4.1** (this fork). `dagr view` wraps long text onto the next lines instead of cutting it with "…": the run title and meta, the purpose and phase lines, task titles, notes and criteria (rows stack in narrow panes), the team section and the inspector. Each block keeps its row budget; only the footer key hints are still shortened. Records that fit at wide widths render exactly as in v0.4.0.

**v0.4.0** (this fork). Contract v3 gains optional descriptive fields:
`run.purpose`, project and task `description`, and a `team` list. A summary
band under the title shows the purpose and one line per phase; it stays
pinned while the graph scrolls. A team section shows each session's role,
agent, live Herdr state, work, goal and branch, from the socket link or a
`herdr agent list` poller on Windows. `dagr view --alert-lead` tells the
orchestrator when a session stops, goes silent, waits for input or falls out
of step with the record, once per state change and only after Herdr took the
message. Installs fetch this fork's releases.

**v0.3.1.** Long graphs now scroll inside their own vertical region;
selected-item detail and command hints remain docked regardless of graph
length. The compact inspector uses a state-colored rounded frame with fixed
footer anchors. Mouse targets, text selection, page navigation, modal prompts,
and extremely tall wrapped detail share the same height-aware layout.

**v0.3.0.** Contract v3 makes the editable message composer the sole action
path while v1/v2 files remain readable with legacy action data inert. Each
submission records its run, task, revision, starter, authority, and exact text
before one addressed Herdr delivery.
The release includes checksum-verified standalone binaries for macOS
(Apple or Intel), Linux (x86-64 or ARM64), and Windows x86-64, with Cargo
needed only for source-build fallback. Contract, model, renderer,
interaction, installer, and width-regression tests cover the shipped paths.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE)
or [MIT license](LICENSE-MIT) at your option. Unless you explicitly
state otherwise, any contribution intentionally submitted for inclusion
in this work by you, as defined in the Apache-2.0 license, shall be
dual-licensed as above, without any additional terms or conditions.
