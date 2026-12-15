# Records policy

Git history is the activity log. Tracked documents hold only what a reader
needs to understand the system now, or to continue active work. Write each
fact in one place. Link to it from other places.

## Kinds of record

| Kind | Home | Lifetime | Holds |
| --- | --- | --- | --- |
| Standing doc | `AGENTS.md`, `CLAUDE.md`, `README.md`, `docs/*.md` | Permanent. Edit in place. | Rules, permissions, contracts and guides. The current system only. |
| Plan workspace | `docs/plans/<initiative>/` | While the plan is active. Close-out deletes most of it. | Master plan, contract docs, phase records, decisions and working files. |
| Scratch | Ignored `tmp/` | Never committed. | Logs, timings, raw benchmark output, large JSON, archives, databases, screenshots, generated builds and failed attempts. |
| Commit message | Git | Permanent. | Slice evidence: checks run with counts, audit findings with their dispositions, and one line per agent with its model. About 30 lines at most. |

Generated artifacts, such as builds, snapshots and bundles, are not tracked.
Build them locally. Track one only when a deployment truly needs the tracked
copy, and say why in the doc that describes the deployment.

## Standing docs

`AGENTS.md` and `CLAUDE.md` hold standing rules and permissions only.

- They carry no dates, no phase chronology, no change log and no "resumes"
  paragraphs.
- They carry no feature specs that repeat `docs/`. They link to the doc.
- They carry no plan status. They can name an active master plan by its path.
  The master plan holds the status.
- They carry no one-time authorization. Put it in the master plan or phase
  README of the work that it authorizes.
- Each is at most 3,000 words. If both files exist, one links to the other.

When a rule changes, edit it in place. Do not append a newer paragraph.

## Plan workspace

```
docs/plans/<initiative>/
  master-plan.md
  <contract>.md                  optional
  phases/phase-NN/
    README.md
    decisions/NNNN-title.md
    working/                     .md and .json only; subfolders allowed
```

| Record | Holds | Limit |
| --- | --- | --- |
| `master-plan.md` | Title, then the line `Status: active` or `Status: complete`. Goal, phases, exits and a **Next** section. | 3,000 words while active. 1,000 words when complete. |
| `<contract>.md` | A contract, catalog or format that this initiative uses. Describe the current state and each format version change. | 3,000 words |
| `phases/phase-NN/README.md` | Scope, entry commit, each exit with its evidence, known limits, links to decisions and a **Next** section. | 900 words |
| `decisions/NNNN-title.md` | One decision: context, options, choice, protected contracts and consequences. After commit, change it only to mark it superseded by a later number. | 700 words |
| `working/*.md` | A design, review or slice note that a later session or another worktree needs. | 3,000 words each |
| `working/*.json` | Small structured data that a later session needs. | 64 KB each |

Rules for the workspace:

- Overwrite **Next** in the phase README and the master plan at every pause.
- `working/` is tracked because `tmp/` exists in one checkout only. Use it for
  documents that a later session or another worktree must read.
- Replace a stale working file in place. Do not add attempt-N, retry,
  addendum, clarification or version copies. Git keeps the old version.
- When a phase skill writes records, they go in the initiative's `working/`
  folder.
- Do not file an agent report that no later session needs. Move its decisions
  into decision records and its findings into the commit message.
- Delete a working file when no later session needs it.

## Close-out

When an initiative finishes, do this in the commit that finishes its last
phase, or right after it:

1. Move lasting knowledge into standing docs: contracts and formats into
   `docs/`, rules into `AGENTS.md`.
2. Rewrite `master-plan.md` in place as a summary of at most 1,000 words:
   `Status: complete`, the outcome, the key decisions with their numbers and
   settings, where the current contracts live, and the known limits. Anything
   that is not in the summary or a standing doc is lost after deletion.
3. Delete every phase README and every `working/` folder. Keep the decision
   records that are still in force. Delete the superseded ones.
4. Fix links to the deleted files and run the records check. A complete
   initiative holds only `master-plan.md`, contract docs and decision records.

## Do not create

- A file under `docs/plans/` that is not in the layout above.
- Logs, binaries, archives, databases, screenshots or large dumps in a tracked
  folder. Git keeps them forever, even after you delete them.
- An attempt-N, retry, addendum, clarification or version copy beside a file
  that already covers the topic. A name with such a suffix is fine when no file
  with the same name stem sits beside it, as in `wire-format-v2.md`.
- A link from a tracked file to `tmp/` or `/tmp/`. Nobody else can open it.
  Quote the number and its settings instead.
- A test fixture in a plan folder. Put it under `tests/fixtures/`.

## Enforcement

Stage the change, then run `python3 tools/check_records.py --staged` before
every commit. Do not commit if it fails. With `--staged` it judges the index,
the content of the next commit. Without it, it also sees uncommitted and
untracked files. The check applies the limits above. It also rejects:

- files outside the layout, and banned types and sizes under `docs/plans/`;
- a missing or wrong `Status:` line, and a missing **Next** section;
- phase READMEs and `working/` files in a complete initiative;
- tracked files over 1 MB, tracked logs, and anything tracked under `tmp/`;
- broken relative links, links into `tmp/`, and named plan paths that no
  longer exist;
- an `AGENTS.md` or `CLAUDE.md` over 3,000 words, or with dated headings or
  dated status lines.

The limits live in this policy and as the constants at the top of the copied
`check_records.py`. They must match. Change both in the same commit.
