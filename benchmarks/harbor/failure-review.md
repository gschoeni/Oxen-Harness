# Local evaluation reviews

## Worker utilization · fast31

The controller launched a replacement after the second completion while
two original workers were still running. It wakes on the first completion,
but a task that needed more disk than was available blocked every later
task. At one three-worker check, 50 GiB of active declarations plus a
16 GiB reserve left about 8.4 GiB of 74.4 GiB free. Even the next 10 GiB
task could not have filled that slot. The first completion has no recorded
free-space sample.

A synthetic two-worker test requires a replacement to start while a slow
peer is still running. Separate tests cover a smaller job that fits exactly,
preservation of skipped jobs, retry order and a bound on overtaking.
The scheduler checks at most one position per configured worker starting
at the first disk-blocked job, using fixed positions in the current plan.

In a four-worker replay of 184 first-pass durations from bench26, scanning
the entire queue **added 23 minutes** at 74 GiB free. Bounding the search
instead saved 30 minutes there and 20 minutes at 76 and 79 GiB, compared
with the original scheduler. At 96 GiB the launch order and elapsed time
were identical. The replay held disk space and job durations constant
and checked every launch against the same storage reserve. This is
development data. It cannot predict live changes in contention, model
cost, quality or elapsed time. The running fast31 controller stays pinned.

## Interrupted single pass · fast27

On December 27 the controller hit its **16 GiB free-space floor**. It had
budget left. The ledger counted $5.818 in token estimates and $6 in holds
for six transport errors against $50, with no open reservations. Docker
also reported read-only metadata during cleanup. The logs do not establish
which process used the space or why Docker became read-only.

The [refreshed report](runs/harbor-e285c51c108f9d319fb5.json) preserves
all 39 previously reported grades and their trace summaries. Three pending
jobs resolved to a pass, a zero and an ungraded verifier download failure.
That leaves **28 passes, 13 zeros, one ungraded and 143 unstarted** out
of 185 eligible tasks. A separate archived setup timeout preceded a retry
that passed. It never started the agent and has no grade.

The pinned build was `79e58ce8`, binary SHA-256
`49f760a82d3e69db710db8b28d06f603127d4d9568a6f9d2a9408c9f8f74c280`.
The controller used four workers and three model slots at low effort.
Summed across 42 jobs, agent execution accounts for 9.37 of 10.78 worker
hours. Median agent time was 577 seconds. Four timeouts alone consumed
2.43 worker hours. These intervals overlap. The old ledger cannot separate
model latency from queueing and tool waits.

| Outcome | Evidence |
| --- | --- |
| Six completed DeepSWE zeros | Negative indexing, recursive reference resolution, child scope initialization, CLI summary arguments, refinement of existing values and generated-code imports failed checks. Each missed one or two new checks. All existing checks passed. |
| Two completed Terminal-Bench zeros | A deployed endpoint returned 404 and an extraction result had zero overlap. |
| Three timeout zeros, one timeout pass | Checkpoints show training still running, a rebuild started and extraction work still pending. A separate sampling job had saved a passing artifact before interruption. |
| Two endpoint zeros, one endpoint pass | Three simultaneous callers saw transport failures. One kept reaching the meter's upstream connection attempt. Two ended on local 429s with no upstream 429 in the ledger. The historical log cannot distinguish slot exhaustion from cooldown for each rejection. |

### Reproductions and controls

* Multiple launches could spend the same free-space headroom. On low space
  the controller raised before collecting active workers' final reports.
  Simulated jobs now share declared storage above the floor. Tests cover a
  temporary dip, persistent pressure, exact fit and continued overlap with
  space available. Docker storage and other host writes remain independent.
* A second caller inside a shared backoff immediately received a local 429.
  With a fake clock it now reaches the upstream once after the delay, with
  no reservation while waiting. Long hints and occupied slots still reject
  within the existing queue policy. The meter records admission and forwarding
  times for future investigations. This cannot restore a network connection.
* Four encoded edit arrays contained literal tabs or newlines after the
  outer JSON decode. Two were in passing trials. These calls failed before
  matching any text. Offline schema replay against the pre-change checkout
  and the fix decoded 0 then 4 of these, and 0 then 7 of 18 encoded arrays
  from the earlier batch. The other 11 stayed invalid. All 7,566 remaining
  edit calls had identical coercion results. No recorded commands or edits
  ran. A synthetic table edit required a prior read and preserved exact
  whitespace. A separate nested options object exercised the same repair.

Both batches are development data. None of these tests establishes that
an interrupted job would pass or that an answer would improve. Keep the
next build in a fresh batch. Use the [validation guide](../README.md#validate-a-harness-change)
with independent workloads for quality, cost per completed pass and latency.

## First full evaluation · December 27, 2026

The first attempt covered all 185 eligible tasks. **137 passed and 48 failed.**
On 21 of those 48, a different attempt on the same build passed. The full
batch stopped before all third attempts ran. This is a local diagnostic
review, with no public ranking or post-fix score.

| Attempt | Graded | Passed | Failed | Ungraded | Unstarted |
| --- | ---: | ---: | ---: | ---: | ---: |
| [First](#attempt-1--48-failures) | 185 | 137 | 48 | 0 | 0 |
| [Second](#attempt-2--55-failures) | 184 | 129 | 55 | 1 | 0 |
| [Third](#attempt-3--23-failures) | 68 | 45 | 23 | 23 | 94 |
| Total | 437 | 311 | 126 | 24 | 94 |

The 126 failures span 84 tasks. Another attempt passed on 57. Only 68 tasks
have three grades. Pooling attempts weights those tasks more heavily.
The 24 [ungraded jobs](#ungraded-jobs) have no score. All verifier zeros
remain in the denominator, including interruptions.

## How to use the review

Find a short trial ID in Oxen Bench or search this page by task. The passes
column lists successful sibling attempt numbers. Each row records the most
specific supported observation and a way to challenge the diagnosis in a
different workflow. The proposed checks are follow-ups unless explicitly
validated below. They do not supply task solutions.

The review covers batch `bench26`, report `harbor-5ae78f1ecd1113bc0082`,
DeepSeek V4.1 Flash at low effort, binary SHA-256
`74c13a7b55a365dc085f5b063190954cb74e84c8a25059a81562fd1587539256`.
The build stayed pinned. All reviewed tasks and retries are development
data. The [validation guide](../README.md#validate-a-harness-change) explains
how to measure transfer with independent workloads.

## Where execution broke

| Evidence | Failed grades | Interpretation |
| --- | ---: | --- |
| DeepSWE with a completed agent turn | 77 | 64 missed only new checks, 6 only existing checks, 7 both. Across 11 trials, 538 expected results were absent from the report. Investigate compilation or discovery before counting assertions. |
| Terminal-Bench with a completed agent turn | 22 | The delivered artifact or behavior diverged. A successful local command alone did not establish correctness. |
| External agent time limit | 17 | No usable steps survived on this binary. HTTP responses establish activity only. The last operation and time spent on it are unknown. Five other interrupted attempts still passed. |
| Agent ended on HTTP 502, 503 or 529 | 9 | Connectivity, provider availability and overload can lead to different repairs. The legacy meter also used 502 for transport failures. Two other attempts with runtime interruptions passed. |
| Reservation refused | 1 | The meter could no longer reserve a dollar for the next request. |

Three tasks failed all three times after completing the agent turn. They
involve scope ownership, error handling and script lifecycle. Other repeated
misses include two tasks that timed out on every attempt.

For the completed turns, test a new consumer in a fresh process. Vary
initialization order, error type or whether the script runs without an
interactive session. For timeouts, inspect a checkpoint with timing evidence
before attributing the cause to a tool or the model. The current CLI writes
partial trajectories. That cannot recover missing steps on the pinned build.

## What changed and what the checks prove

Tool signals count calls. At least one appeared in 68 failed and 145 passing
trials. A trial can have several signals. None establishes the cause of the
final score.

| Signal | Observation | Reproduction and boundary |
| --- | --- | --- |
| E · unchanged edit | 28 mixed batches with an identical replacement in 17 failed trials. In 18 cases the same batch minus that replacement succeeded within three calls. | A configuration edit with repeated unchanged context now succeeds. Missing, ambiguous, overlapping, unread and all-unchanged requests still fail atomically. Only changed text appears in the patch. |
| G · missing Git identity | 54 failed and 120 passing trials hit an identity error. A successful commit command followed within four calls in 49 and 115 respectively. | A fresh temporary Git repository can commit. Explicit author, committer and user identities survive. No config files change. New batches opt in per guest process. Existing batch settings stay pinned. |
| P · newly detected filtered failure | Offline classification retained all 763 old warnings and added 409 across 33 failed and 72 passing trials. 126 new warnings were in failed trials. | Broken Rust and TypeScript builds piped through a successful filter produced warnings. Fixed builds, replayed log files and quoted command text stayed quiet. Exit status is preserved. Commands from traces were never executed. |

An end-to-end CLI fixture scripted the same tool calls in a fresh TypeScript
consumer with a valid and an invalid edit. Both commits succeeded. The
broken build alone caused one verification reminder. This validates message
delivery. It does not measure a model's ability to recover or the extra
inference cost. A warning is a reason to inspect the producer, especially
when output from several commands is mixed.

### Preventing a queue of infrastructure failures

Harbor wrote a finished job summary and exited successfully even when
Docker could not resolve its image registry. Checking the process status
and summary alone let the scheduler continue. The new launch check examines
execution and verifier metadata. Replaying those fields on all 461 eligible
jobs caught every one of the 21 startup failures, retained all 437 grades
and kept three later ungraded interruptions separate. No containers ran
during that replay.

The meter now checks capacity before launching a container and pauses new
dispatch after a full four-request window of consecutive gateway failures.
Active jobs can still recover within the cap. A simulated recovery reset
the pause, and an exhausted ledger launched no containers. A loopback test
distinguished a connection error from an upstream response without retaining
private exception text. The historical data cannot identify the origin of
every 502. No reservations were released or grades rewritten.

The recorded batch total was $134.369 against its $135 allowance. It
includes $83.369 in token estimates, $50 in unpriced holds and $1 unsettled.
This is a conservative spending guard. Actual charges require billing data.

## Attempt 1 · 48 failures

### DeepSWE · attempt 1

| Trial and task | Passes on other attempts | Evidence | Tool signals | Next independent check |
| --- | --- | --- | --- | --- |
| `McRYqEk` · awilix-async-container-initialization | None | 23/24 new, 162/162 existing. A shared instance gets initialized in a child scope. | G1, P2 | Compare parent-first and child-first access with different overrides. |
| `KYdyh7d` · cliffy-config-file-parsing | 2, 3 | 36/37 new, 451/451 existing. Nested settings parse differently. | G1 | Round-trip equivalent nested and flat settings through the public reader. |
| `VfyjQnB` · csstree-shorthand-expansion-compression | 2, 3 | 74/79 new, 16715/16715 existing. Shorthand does not survive multiple layers. | — | Expand then re-encode several equivalent forms. |
| `2uT4C5T` · dateutil-rfc5545-timezone-interop | 2 | 65/67 new, 2035/2035 existing. Reconstruction calls a module as a function. | E1 | Load the rendered artifact in a fresh consumer namespace. |
| `ZmyvnuX` · effect-sse-httpapi-streaming | 2 | 46/47 new, 70/70 existing. Streaming response headers diverge. | G1 | Compare direct and stream-created responses before and after consumption. |
| `2MbPQSp` · etree-xml-diff-patch | 2, 3 | 51/52 new, 15/15 existing. A formatting operation produces a different edit. | G1 | Apply the edit and compare content and a second format pass. |
| `uBkfgrR` · expr-try-catch-errors | None | 78/79 new, 66265/66265 existing. A retry error occurs outside the handler phase. | — | Inject faults before, inside and after the handler. |
| `xjVobMV` · gql-incremental-graphql-delivery | None | 17/17 new, 810/811 existing. An unsupported transport stopped raising an error. | E2, P7 | Exercise a supported and unsupported transport through the old API. |
| `CSNACNc` · happy-dom-deterministic-intersectionobserver | None | 13/14 new, 9/9 existing. A threshold notification misses a short deadline. Load and logic are confounded. | E1, G1 | Signal delivery with a barrier and drive the threshold with virtual time. |
| `nwFf5Cw` · helm-array-merge-strategies | None | 47/47 new, 10/12 existing. A valid annotation triggers a missing-path warning. | — | Compare valid and truly missing paths under both syntaxes. |
| `UiEygUU` · kea-atomic-signal-selectors | None | 11/12 new, 139/139 existing. Hybrid engine toggling changes behavior. | — | Run enable, disable and re-enable on a fresh instance. |
| `fTBjjX3` · kgateway-consistent-hash-policy | None | 0/2 new, 214/214 existing. A policy configuration subcase fails. | G1 | Compare inherited, omitted and explicit overrides with the same input. |
| `SNE5zdD` · meriyah-explicit-resource-declarations | None | 46/49 new, 51469/51469 existing. Invalid syntax produces the wrong diagnostic. | G1 | Check error kind and location alongside rejection on fresh malformed inputs. |
| `hUWqDy3` · obsidian-linter-auto-table-of-contents | None | 0/41 new, 1131/1131 existing. 41 absent. No new results were collected. | G1, P1 | Verify compilation and discovery in a clean consumer. |
| `gDiRkD9` · obsidian-linter-scoped-ignore-markers | 2 | 0/33 new, 1133/1133 existing. Agent saw HTTP 502 after 55 recorded rounds. | E1 | Distinguish transport failure from a provider rejection and simulate recovery. |
| `CU6rzmu` · ofetch-per-origin-circuit-breaker | 2 | 0/47 new, 13/13 existing. Agent saw HTTP 503 after 0 recorded rounds. | — | Distinguish transport failure from a provider rejection and simulate recovery. |
| `mQ6xsKo` · opa-rego-rule-profiling | 2 | 0/25 new, 6/6 existing. 25 absent. Agent saw HTTP 502 after 68 recorded rounds. | — | Distinguish transport failure from a provider rejection and simulate recovery. |
| `PRLK5bs` · opa-template-string-reconstruction | 2 | 0/5 new, 4/4 existing. Agent saw HTTP 503 after 102 recorded rounds. | — | Distinguish transport failure from a provider rejection and simulate recovery. |
| `K6bmnwi` · oxvg-structural-selector-preservation | 2 | 0/6 new, 62/62 existing. A structural selector is lost. | G1 | Round-trip a nested selector and an unrelated sibling. |
| `jSiSR64` · pebble-durability-wait-apis | 2 | 58/59 new, 44/44 existing. An error remains latched after a state change. | G1 | Check failure, recovery and subsequent reuse against a fresh object. |
| `LHN3K7g` · pest-character-class-coalescing | None | 103/104 new, 249/250 existing. Negation interacts with range merging and existing diagnostics. | G1, P2 | Compare normalized and unmerged forms, including an invalid range. |
| `TL9GiAb` · prometheus-transactional-reload-status | None | 0/15 new, 0/82 existing. 97 absent. The build fails before either result group reports. | E1, G1, P6 | Compile the package and check discovery separately. |
| `SLapHEd` · prometheus-typed-label-sorting | 2 | 16/17 new, 28/28 existing. A numeric comparison diverges at an extreme. | G1, P4 | Check equality, ordering and symmetry at both bounds. |
| `4NRwt5F` · pwntools-tube-multiplexing | None | 72/73 new, 1/1 existing. An acknowledgment is lost around concurrent open and close. | — | Order open, acknowledgment and close explicitly and compare with serial execution. |
| `uRHaq26` · python-statemachine-state-data-scoping | 2 | 70/72 new, 1286/1286 existing. State persists beyond a lifecycle boundary. | P4 | Compare reuse and fresh construction in sync and async paths. |
| `7WTV6Wj` · scc-bounded-memory-spilling | None | 28/31 new, 286/286 existing. Bounded rendering changes multiline ordering. | G1 | Compare complete and bounded renders at adjacent limits. |
| `hYzyPTb` · sqlfmt-create-table-ddl-formatting | None | 30/32 new, 1267/1273 existing. 4 absent. Both absent result IDs and reported failures occur. | G1 | Reconcile collection first, then run the reported failures in isolation. |
| `QCnAoBJ` · tengo-callable-instance-isolation | 2 | 22/23 new, 122/122 existing. A clone retains shared nested callables. | G1 | Mutate the clone and observe the original independently. |
| `BSMiTbx` · termenv-preserve-ansi-resets | None | 28/35 new, 87/87 existing. Truncation loses formatting overrides. | G1 | Cross default, global and per-call settings around the limit. |
| `iqR8CNH` · testem-per-launcher-reports | None | 64/65 new, 469/469 existing. Report field delimiters differ. | G1 | Parse emitted records with a separate reader and compare field boundaries. |
| `S9cDmkJ` · textual-kitty-key-phases | None | 19/23 new, 57/57 existing. A legacy fallback loses modifiers. | E1, G1 | Compare old and direct paths on the same modified input. |
| `wCEg46C` · tomlkit-toml-table-converters | 2 | 0/60 new, 964/964 existing. 60 absent. Agent saw HTTP 529 after 113 recorded rounds. | — | Distinguish transport failure from a provider rejection and simulate recovery. |
| `F6YCFXK` · ts-pattern-match-each | 2 | 0/85 new, 6/6 existing. 85 absent. A typed consumer fails compilation before assertions run. | G1, P3 | Compile against the exported interface in a clean client. |
| `wRvVvmt` · updo-policy-alerting | None | 11/17 new, 123/123 existing. 6 absent. A package build prevents result collection. | G1 | Compile the affected package separately from the surrounding suite. |
| `ZfUn3fb` · wasmi-trap-coredumps | None | 20/22 new, 58/58 existing. Saved numeric locals differ by type. | E3, P5 | Independently decode integer and floating-point round trips. |
| `indDywA` · ytt-jsonpath-query-api | 2 | 102/103 new, 1/1 existing. A filter behaves differently on non-collections. | G1 | Compare scalar, empty and populated inputs. |

### Terminal-Bench 2.1 · attempt 1

| Trial and task | Passes on other attempts | Evidence | Tool signals | Next independent check |
| --- | --- | --- | --- | --- |
| `27fshow` · bn-fit-modify | 3 | Graph or intervention sample structure differs. | — | Compare a tiny deterministic example with independent structural invariants. |
| `8JHXzbd` · configure-git-webserver | 3 | An end-to-end deployment check fails. | — | Use a fresh client and distinguish readiness from application failure. |
| `KiSBno5` · extract-elf | 3 | The result has no overlap with the reference. | — | Check the input representation and units independently. |
| `GQGDPgj` · extract-moves-from-video | None | Agent deadline at 1,800 s. 61 HTTP 200 responses, no saved steps. | — | Inspect the last checkpoint for progress, a slow call or a blocked tool. |
| `3gv5SA9` · gpt2-codegolf | None | Agent deadline at 900 s. 53 HTTP 200 responses, no saved steps. | — | Inspect the last checkpoint for progress, a slow call or a blocked tool. |
| `dVnbX5m` · large-scale-text-editing | None | A script lacks a durable save or termination step. | — | Run only the submitted script in a clean directory and reopen its output. |
| `ptTnw3N` · make-doom-for-mips | None | Agent deadline at 900 s. 134 HTTP 200 responses, no saved steps. | — | Inspect the last checkpoint for progress, a slow call or a blocked tool. |
| `WYrb6f6` · make-mips-interpreter | None | The expected program output is absent. | — | Check a clean launch, exit status and artifact existence. |
| `M2CJVzU` · model-extraction-relu-logits | 2 | A numeric output is missing a row. | — | Compare input and output key coverage on an independent small example. |
| `9dizSpT` · raman-fitting | None | The fitted peak count differs. | — | Compare model conventions and residuals on known one- and two-peak inputs. |
| `mJQ6VQe` · torch-pipeline-parallelism | None | Parallel and serial gradients diverge. | — | Use a fixed seed and compare intermediate reductions with a serial reference. |
| `juBKCAh` · train-fasttext | None | Agent deadline at 3,600 s. 77 HTTP 200 responses, no saved steps. | — | Inspect the last checkpoint for progress, a slow call or a blocked tool. |

## Attempt 2 · 55 failures

### DeepSWE · attempt 2

| Trial and task | Passes on other attempts | Evidence | Tool signals | Next independent check |
| --- | --- | --- | --- | --- |
| `MaQwt9N` · arktype-json-schema-refs-dependencies | 1, 3 | 23/25 new, 1679/1679 existing. Nested references fail in recursive schemas. | E1, G1, P1 | Round-trip direct and indirect references at two depths. |
| `AmdtcvM` · awilix-async-container-initialization | None | 23/24 new, 162/162 existing. A shared instance gets initialized in a child scope. | G1, P3 | Compare parent-first and child-first access with different overrides. |
| `SQjvaoy` · bandit-structured-nosec-directives | 1 | 67/69 new, 280/282 existing. Multiline directives change the merged set or its counts. | E1, G1 | Compare equivalent single-line and multiline inputs and check the old syntax. |
| `9seqFLT` · boa-hierarchical-evaluation-cancellation | 1, 3 | 0/17 new, 7/7 existing. 17 absent. A consumer cannot compile against a type. New checks are absent. | P1 | Compile a separate consumer before interpreting assertion counts. |
| `qoaX5Ur` · dynamodb-toolbox-lazy-recursive-schemas | 1, 3 | 36/37 new, 1267/1267 existing. Recursive serialization loses reference semantics. | E1, G1, P16 | Decode a shared subobject and a cycle independently. |
| `y9rgHdT` · expr-try-catch-errors | None | 78/79 new, 66265/66265 existing. Custom errors and type-based errors receive different handling. | G1, P1 | Run the same operation with built-in, wrapped and custom errors. |
| `TwHWkVT` · gql-incremental-graphql-delivery | None | 17/17 new, 810/811 existing. An unsupported transport stopped raising an error. | P7 | Exercise a supported and unsupported transport through the old API. |
| `B2K9CLT` · happy-dom-deterministic-intersectionobserver | None | 13/14 new, 9/9 existing. A threshold notification misses a short deadline. Load and logic are confounded. | P1 | Signal delivery with a barrier and drive the threshold with virtual time. |
| `pLo68JX` · helm-array-merge-strategies | None | 47/47 new, 10/12 existing. A valid annotation triggers a missing-path warning. | E1 | Compare valid and truly missing paths under both syntaxes. |
| `tbeMasY` · httpx-streaming-json-iteration | 1 | 107/108 new, 1404/1404 existing. A failed asynchronous read leaves cleanup incomplete on one backend. | G1, P2 | Inject failure mid-stream and observe closure on both backends. |
| `hgQCxgL` · ink-grid-box-layout | 1 | 23/25 new, 49/49 existing. Layout sizing differs under a fixed maximum. | — | Vary the bound around the intrinsic size. |
| `5NpQhMg` · kea-atomic-signal-selectors | None | 9/12 new, 139/139 existing. Map and set updates have the wrong granularity. | G1, P1 | Observe changed and unchanged keys separately. |
| `dCtNuSw` · kgateway-consistent-hash-policy | None | 0/2 new, 214/214 existing. A policy configuration subcase fails. | G1 | Compare inherited, omitted and explicit overrides with the same input. |
| `LPJLYYM` · kombu-single-active-consumer-priority | 1 | 84/85 new, 1421/1421 existing. Priority transitions and cancellation disagree. | — | Exercise both orders of demotion and cancellation with a barrier. |
| `NRf4UmT` · koota-composite-trait-aspects | 1 | 49/51 new, 172/172 existing. A composite trait change is lost. | G1 | Observe a nested mutation and replacement separately. |
| `YFkRzou` · koota-deferred-mutation-buffer | 1 | 68/71 new, 128/128 existing. Deferred changes notify incorrectly. | E1, G1 | Compare canceling and cumulative changes in one delivery cycle. |
| `rDzRD86` · koota-entity-snapshot-rollback | 1 | 83/84 new, 47/47 existing. Repeated snapshot restoration diverges. | G1, P3 | Restore twice and compare state with a fresh instance. |
| `5zu8Axh` · mashumaro-flattened-dataclass-fields | 1 | 63/66 new, 30014/30014 existing. Flattening collides with aliases. | — | Compare unique and duplicate names across levels. |
| `YWeWiYd` · meriyah-explicit-resource-declarations | None | 46/49 new, 51469/51469 existing. Invalid syntax produces the wrong diagnostic. | G1 | Check error kind and location alongside rejection on fresh malformed inputs. |
| `Q9dQjCe` · obsidian-linter-auto-table-of-contents | None | 37/41 new, 1131/1131 existing. Heading formatting or link normalization diverges. | G1, P1 | Compare equivalent titles containing punctuation and whitespace. |
| `JKHTgF3` · onedump-dump-encryption-pipeline | 1 | 15/82 new, 6/6 existing. 67 absent. The external build fails before new results appear. | G1 | Check independent package compilation before counting assertions. |
| `TmiLBBY` · participle-grammar-conflict-analysis | 1 | 90/91 new, 153/153 existing. A clean input triggers a grammar diagnostic. | G1 | Pair the clean case with a single invalid mutation. |
| `vxqAPdZ` · pest-character-class-coalescing | None | 102/104 new, 249/250 existing. Negation interacts with range merging and existing diagnostics. | P9 | Compare normalized and unmerged forms, including an invalid range. |
| `2KvCcJW` · prometheus-transactional-reload-status | None | 10/15 new, 82/82 existing. A concurrent update disagrees with externally visible state. | E2, G1, P1 | Synchronize two updates and observe the public status. |
| `fSKiJNY` · pwntools-tube-multiplexing | None | 72/73 new, 1/1 existing. An acknowledgment is lost around concurrent open and close. | E3, P5 | Order open, acknowledgment and close explicitly and compare with serial execution. |
| `UAU9fH3` · quill-shared-toolbar-focus | 1 | 12/13 new, 22/22 existing. Shared toolbar state is lost across focus changes. | E1, G1, P5 | Switch focus twice and compare with the original active state. |
| `rFw6MCL` · scc-bounded-memory-spilling | None | 28/31 new, 286/286 existing. Bounded rendering changes multiline ordering. | P1 | Compare complete and bounded renders at adjacent limits. |
| `bYf8VNp` · sqlfmt-create-table-ddl-formatting | None | 32/32 new, 1156/1273 existing. 117 absent. Existing result IDs disappear from the report. | G1 | Compare discovered identifiers against a clean run before assigning blame. |
| `wdhNyiW` · sqlite-utils-safe-import-checkpoints | 1 | 59/60 new, 1038/1038 existing. A command-line mode exits unsuccessfully. | G1 | Launch the installed entry point from an empty directory. |
| `WhYV8Yi` · termenv-preserve-ansi-resets | None | 32/35 new, 87/87 existing. Truncation loses formatting overrides. | E2, G1, P3 | Cross default, global and per-call settings around the limit. |
| `f99TyAs` · testem-per-launcher-reports | None | 64/65 new, 469/469 existing. Report field delimiters differ. | G1 | Parse emitted records with a separate reader and compare field boundaries. |
| `p2ZSX3S` · textual-kitty-key-phases | None | 19/23 new, 57/57 existing. A legacy fallback loses modifiers. | G1, P2 | Compare old and direct paths on the same modified input. |
| `6FkiqWz` · updo-policy-alerting | None | 13/17 new, 123/123 existing. 4 absent. A package build prevents result collection. | G1 | Compile the affected package separately from the surrounding suite. |
| `x8pfREk` · wasmi-trap-coredumps | None | 20/22 new, 58/58 existing. Saved numeric locals differ by type. | E5, G1, P11 | Independently decode integer and floating-point round trips. |
| `KZJEuGn` · yaegi-go-embed-directives | 1 | 0/38 new, 0/58 existing. 96 absent. A build failure leaves both result groups empty. | P2 | Compile from a clean checkout and check test discovery. |

### Terminal-Bench 2.1 · attempt 2

| Trial and task | Passes on other attempts | Evidence | Tool signals | Next independent check |
| --- | --- | --- | --- | --- |
| `kCsds6T` · bn-fit-modify | 3 | Graph or intervention sample structure differs. | — | Compare a tiny deterministic example with independent structural invariants. |
| `aqrUuqZ` · build-pov-ray | 1, 3 | A built artifact fails the source provenance check. | — | Rebuild from the submitted tree in a clean directory and compare origin metadata. |
| `kqvYpbT` · chess-best-move | 1 | The result omits tied optima. | — | Compare a unique optimum and several ties under input permutation. |
| `XqgBBXw` · configure-git-webserver | 3 | An end-to-end deployment check fails. | — | Use a fresh client and distinguish readiness from application failure. |
| `tdmJVAu` · extract-elf | 3 | The result has no overlap with the reference. | — | Check the input representation and units independently. |
| `pRsmjDi` · extract-moves-from-video | None | Agent deadline at 1,800 s. 76 HTTP 200 responses, no saved steps. | — | Inspect the last checkpoint for progress, a slow call or a blocked tool. |
| `LpcQZzy` · filter-js-from-html | 1 | Agent deadline at 1,800 s. 139 HTTP 200 responses, no saved steps. | — | Inspect the last checkpoint for progress, a slow call or a blocked tool. |
| `jFWJs7J` · gcode-to-text | 1 | Agent deadline at 900 s. 63 HTTP 200 responses, no saved steps. | — | Inspect the last checkpoint for progress, a slow call or a blocked tool. |
| `UfQaaTT` · gpt2-codegolf | None | Agent deadline at 900 s. 71 HTTP 200 responses, no saved steps. | — | Inspect the last checkpoint for progress, a slow call or a blocked tool. |
| `z6cHMxn` · install-windows-3.11 | 1 | Agent deadline at 3,600 s. 192 HTTP 200 responses, no saved steps. | — | Inspect the last checkpoint for progress, a slow call or a blocked tool. |
| `FCPmEDc` · large-scale-text-editing | None | A script lacks a durable save or termination step. | — | Run only the submitted script in a clean directory and reopen its output. |
| `tRREMiM` · make-doom-for-mips | None | Agent deadline at 900 s. 74 HTTP 200 responses, no saved steps. | — | Inspect the last checkpoint for progress, a slow call or a blocked tool. |
| `7CXoEmy` · make-mips-interpreter | None | Agent deadline at 1,800 s. 166 HTTP 200 responses, no saved steps. | — | Inspect the last checkpoint for progress, a slow call or a blocked tool. |
| `uw5CQb8` · mteb-retrieve | 1 | The retrieved result differs. | — | Compare ranking with a small independently enumerated example. |
| `pNcZAHK` · overfull-hbox | 1 | Agent deadline at 750 s. 28 HTTP 200 responses, no saved steps. | — | Inspect the last checkpoint for progress, a slow call or a blocked tool. |
| `R585xUB` · pytorch-model-cli | 1 | Predictions differ at the public command line. | — | Compare direct and command-line results from the same saved inputs. |
| `Nit89Cw` · raman-fitting | None | The fitted peak count differs. | — | Compare model conventions and residuals on known one- and two-peak inputs. |
| `VpoLBkA` · sam-cell-seg | 1 | Mask alignment falls below the quality threshold. | — | Check coordinate transforms on an asymmetric synthetic mask. |
| `ktiZFu4` · torch-pipeline-parallelism | None | Agent deadline at 900 s. 67 HTTP 200 responses, no saved steps. | — | Inspect the last checkpoint for progress, a slow call or a blocked tool. |
| `9zJMN3G` · train-fasttext | None | Agent deadline at 3,600 s. 53 HTTP 200 responses, no saved steps. | — | Inspect the last checkpoint for progress, a slow call or a blocked tool. |

## Attempt 3 · 23 failures

### DeepSWE · attempt 3

| Trial and task | Passes on other attempts | Evidence | Tool signals | Next independent check |
| --- | --- | --- | --- | --- |
| `uo4esZm` · abs-module-cache-flags | 1, 2 | 16/20 new, 3/3 existing. 4 absent. A package has no reported checks while siblings report results. | G1, P4 | Run that package alone and compare collection with a clean checkout. |
| `mFLgF6u` · anko-typed-variable-bindings | 1, 2 | 8/9 new, 94/94 existing. The typed binding fails in a representative workflow. | G1 | Compile a standalone client, then exercise the same binding at runtime. |
| `HZJvShd` · awilix-async-container-initialization | None | 23/24 new, 162/162 existing. A shared instance gets initialized in a child scope. | P4 | Compare parent-first and child-first access with different overrides. |
| `pEwFjjo` · bandit-incremental-cache-control | 1, 2 | 84/88 new, 275/275 existing. Command-line cache counters disagree. | — | Compare clean, warm and invalidated runs on identical input. |
| `pAAwQq8` · bandit-structured-nosec-directives | 1 | 69/69 new, 281/282 existing. Multiline directives change the merged set or its counts. | — | Compare equivalent single-line and multiline inputs and check the old syntax. |
| `WrfLSTL` · claude-code-by-agents-recursive-delegation | 1, 2 | 2/7 new, 31/31 existing. Delegated execution loses a child failure. | G1, P4 | Compare the parent result for succeeding and failing children. |
| `iuPFaFy` · dateutil-rfc5545-timezone-interop | 2 | 65/67 new, 2035/2035 existing. Reconstruction calls a module as a function. | G1 | Load the rendered artifact in a fresh consumer namespace. |
| `hWbvSxB` · effect-sse-httpapi-streaming | 2 | 45/47 new, 70/70 existing. Streaming response headers diverge. | G1, P4 | Compare direct and stream-created responses before and after consumption. |
| `bKJZcmu` · eicrud-keyset-pagination-cursor | 1, 2 | 10/14 new, 164/168 existing. Cursor validation disagrees on malformed input and existing behavior. | G1 | Mutate one field at a time from a valid cursor. |
| `JphDQok` · expr-try-catch-errors | None | 78/79 new, 66265/66265 existing. Custom errors and type-based errors receive different handling. | G1 | Run the same operation with built-in, wrapped and custom errors. |
| `SmRKYyA` · fastapi-deprecation-response-headers | 1, 2 | 134/137 new, 3134/3134 existing. Middleware counts differ by route. | G1 | Interleave unrelated requests and compare route-local counts. |
| `htkT2Dg` · go-critic-doc-link-checker | 1, 2 | 0/3 new, 16/16 existing. 3 absent. Agent saw HTTP 502 after 68 recorded rounds. | — | Distinguish transport failure from a provider rejection and simulate recovery. |
| `N85otz3` · httpx-streaming-json-iteration | 1 | 0/108 new, 1404/1404 existing. Agent saw HTTP 502 after 0 recorded rounds. | — | Distinguish transport failure from a provider rejection and simulate recovery. |

### Terminal-Bench 2.1 · attempt 3

| Trial and task | Passes on other attempts | Evidence | Tool signals | Next independent check |
| --- | --- | --- | --- | --- |
| `ySteJaZ` · chess-best-move | 1 | The result omits tied optima. | — | Compare a unique optimum and several ties under input permutation. |
| `HXJhzyJ` · compile-compcert | 1, 2 | Agent deadline at 2,400 s. 80 HTTP 200 responses, no saved steps. | — | Inspect the last checkpoint for progress, a slow call or a blocked tool. |
| `4wfoGZ6` · extract-moves-from-video | None | Agent deadline at 1,800 s. 50 HTTP 200 responses, no saved steps. | — | Inspect the last checkpoint for progress, a slow call or a blocked tool. |
| `ZiiTTeT` · filter-js-from-html | 1 | Sanitization both misses cases and changes clean content. | — | Compare preservation of clean markup with a trusted validator on synthetic data. |
| `dXir5Jv` · gcode-to-text | 1 | The output contains placeholder text. | — | Validate each artifact for completeness before delivery. |
| `WtxZtPn` · gpt2-codegolf | None | Agent deadline at 900 s. 58 HTTP 200 responses, no saved steps. | — | Inspect the last checkpoint for progress, a slow call or a blocked tool. |
| `sXHCL58` · large-scale-text-editing | None | A script lacks a durable save or termination step. | — | Run only the submitted script in a clean directory and reopen its output. |
| `KPHePvr` · largest-eigenval | 1, 2 | Agent saw HTTP 502 after 12 recorded rounds. | — | Distinguish transport failure from a provider rejection and simulate recovery. |
| `ei8BYkd` · log-summary-date-ranges | 1, 2 | Agent saw HTTP 502 after 0 recorded rounds. | — | Distinguish transport failure from a provider rejection and simulate recovery. |
| `bBEdtS2` · multi-source-data-merger | 1, 2 | Agent saw HTTP 402 after 0 recorded rounds. No room for a new reservation after gateway errors. | — | Simulate an exhausted ledger before scheduling. |

## Ungraded jobs

| Attempt | Trial and task | Evidence and follow-up |
| --- | --- | --- |
| 2 | `Zfv83xJ` · koota-query-predicates | Verifier time limit. Check verifier progress and runtime separately. |
| 3 | `SJ4c5a3` · fastapi-implicit-head-options | A required file disappeared. Keep the run directory outside temporary storage. |
| 3 | `ZJ2Z6t6` · go-genai-streamed-function-args | Image registry DNS lookup failed before agent launch. Restore container network access. |
| 3 | `YhNpHbL` · go-git-worktree-merge-conflicts | Image registry DNS lookup failed before agent launch. Restore container network access. |
| 3 | `KAo4ctY` · goreleaser-retry-publish-auditing | Image registry DNS lookup failed before agent launch. Restore container network access. |
| 3 | `abxVp63` · gql-incremental-graphql-delivery | Image registry DNS lookup failed before agent launch. Restore container network access. |
| 3 | `z6peaiY` · happy-dom-abort-pending-body-reads | Image registry DNS lookup failed before agent launch. Restore container network access. |
| 3 | `hNBzmZt` · happy-dom-deterministic-intersectionobserver | Image registry DNS lookup failed before agent launch. Restore container network access. |
| 3 | `Dxhs6gr` · helm-array-merge-strategies | Image registry DNS lookup failed before agent launch. Restore container network access. |
| 3 | `UVBLEUA` · httpx-deterministic-cookie-store | Image registry DNS lookup failed before agent launch. Restore container network access. |
| 3 | `vU2FSxe` · httpx-multipart-response-parsing | Image registry DNS lookup failed before agent launch. Restore container network access. |
| 3 | `HHB2RXF` · igel-persist-feature-schema | Image registry DNS lookup failed before agent launch. Restore container network access. |
| 3 | `nVRKbCq` · ink-grid-box-layout | Image registry DNS lookup failed before agent launch. Restore container network access. |
| 3 | `cNGiHn2` · install-windows-3.11 | A required file disappeared. Keep the run directory outside temporary storage. |
| 3 | `VGVtMk3` · llm-inference-batching-scheduler | Image registry DNS lookup failed before agent launch. Restore container network access. |
| 3 | `tn3hqub` · mailman | Image registry DNS lookup failed before agent launch. Restore container network access. |
| 3 | `is4zSbp` · make-doom-for-mips | Image registry DNS lookup failed before agent launch. Restore container network access. |
| 3 | `5FAeiDG` · make-mips-interpreter | Image registry DNS lookup failed before agent launch. Restore container network access. |
| 3 | `QqntVqj` · mcmc-sampling-stan | Image registry DNS lookup failed before agent launch. Restore container network access. |
| 3 | `B3uyjtL` · merge-diff-arc-agi-task | Image registry DNS lookup failed before agent launch. Restore container network access. |
| 3 | `4nFWNLG` · model-extraction-relu-logits | Image registry DNS lookup failed before agent launch. Restore container network access. |
| 3 | `TLiNL3e` · modernize-scientific-stack | Image registry DNS lookup failed before agent launch. Restore container network access. |
| 3 | `N5kvMyA` · mteb-leaderboard | Image registry DNS lookup failed before agent launch. Restore container network access. |
| 3 | `AhR24mX` · mteb-retrieve | Image registry DNS lookup failed before agent launch. Restore container network access. |
