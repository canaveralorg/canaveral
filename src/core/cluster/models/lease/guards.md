# Lease guard coverage

Finite induction checks all successors of arbitrary invariant states in
the configured domains. A second unrestricted run from the protocol's
initial state checks the primary workload guarantee. Scripted witnesses
check only their scheduled steps. [Results and bounds](README.md#run)
give the reproducible check names and counterexample lengths.

| Mechanism | Mutation and expected result | Evidence |
| --- | --- | --- |
| Pin excludes a new promised reservation | `reserve-over-pin` fails `KernelInduction/Inv`, `KernelSafety/Guarantee` and `PinInduction/Inv` | Proven by finite induction in the reservation and local pin layers. |
| Storage excludes a live promised reservation | `store-over-reserve` fails both kernel checks and `PinInduction/Inv`. `leader-over-promise` and `follower-over-promise` fail the Raft storage regressions. | Proven by finite induction for abstract and local reservation exclusion. Leader and follower wiring is witnessed. |
| Pins last through unresolved commitment | `timed-pin` fails both kernel checks and `InheritedMinority/Guarantee`. `legacy-gates` fails `EarlyMajority/Guarantee`. | Proven by finite induction in the reservation layer. Inheritance is witnessed. |
| Durable pin retention through crash and overwrite | `volatile-pin`, `forget-on-overwrite` fail `PinInduction/Retention`; `volatile-pin` fails `RebootedMinority/Guarantee`. | Proven by finite induction for bounded local logs. Only crash has a Raft workload witness. |
| Live carry requires tail-length reservations | `expire-support` fails both kernel checks. `unscaled-promise` fails `PromiseTimingSafety/Guarantee`. | Reservation inclusion is inductive in the kernel. One challenge bound is checked separately in `PromiseTimingInduction`; joint clock/Raft projection remains pending. |
| Only a live workload can carry, with half the current list | `insufficient-blockers` and `carry-starts` fail both kernel checks. `single-promise` fails `ThreeBlocking/Guarantee`. | Proven in the kernel, with concrete three-voter witness. |
| Targeting and fresh majority contact | `TargetPin` finds unrelated carry with a target pin. `global-pin` removes that reachability. `MajorityDrain/promise-with-majority` shows a renewed stall despite successful prefix-only communication. | Scripted availability checks, with no workload-safety claim from either diagnostic. |
| Old-list signatures remain scoped | `untagged` fails both kernel checks | Proven by finite induction. |
| Scope seal precedes new-only authority, and sealed voters do not issue old promises | `no-seal` and `unsealed` fail both kernel checks | Proven by finite induction. Actual Raft membership cut projection is assumed. |
| Joint choice requires independent majorities | `old-only` fails both kernel checks | Proven by finite induction. |
| Joint barrier and local waits | `old-only` and `new-only` fail `MembershipTurnover/JointEvidence`. `skip-install` and `skip-cutoff` fail `LocalWait`. | Historical matches are fixed at barrier commitment. The successor applies the grant on either side of installation. |
| Old-list seal identity and persistence | `wrong-cut` and `wrong-epoch` fail `FinalEvidence`. `forget-seal` fails `SealPersistence`. `early-seal` and `promise-after-seal` fail `SealDrain`. | One exact membership transition and one seal issuer restart. |
| No loss while execution or its stop tail is live | `no-seal`, `short-reserve`, `no-wait`, `ignore-reserve` and `new-only-loss` fail `MembershipTurnoverSafety/Guarantee`. | Checks the first durable quorum, commitment and application. A new-only decision while joint can cross a live old-list carry. |
| A fresh loss follows the ordinary execution window | `early-append` fails both kernel checks | Proven by finite induction at the elapsed-time interface. |
| Fresh loss waits from the local applied grant cutoff | `ignore-grant-cutoff` fails `GrantRaceSafety/Guarantee` | Wire regression under exact clocks. |
| Repeated ordinary grants drain before loss, given the exact commit position | `ignore-grant-cutoff`, `skip-install-wait`, `equal-rates`, `omit-stop-tail`, `omit-wake-error`, `reuse-clock-origin` and `stale-sign` fail `LossDrain/Guarantee` | Bounded search: one target, one pending grant, one packet slot, one unresolved loss, rates 1–2, ages saturating at the wait and a leader counter saturating after one change. Grant commit is a separate step from application; loss resolution commits and applies in one action. The exact-prefix boundary is assumed, not checked. `stale-sign` gives a deposed issuer's reply a grant; signer eligibility is not modelled. |
| The host stops by the first durable majority for loss | `skip-install-wait`, `ignore-grant-cutoff`, `omit-stop-tail` and `omit-wake-error` fail `LossCommit/Guarantee` | Free interleavings through six ticks with one leader and two participating voters out of three. |
| A majority counts distinct reports for the same prefix | `duplicate-receipt` fails `LossCommit/ExactCommit`. `stale-receipt`, `index-only-receipt` and `keep-credits` fail `LossCommitOverwrite/ExactCredits`. | Reports identify their voter, term, leader, epoch and full log prefix. A duplicate can supply both receipts if counted twice. The other mutations check credit validity on one schedule, before commit. |
| Applying a conflict preserves an independent retry | `forget-overwrite`, `volatile-pin`, `retire-on-learn` and `retire-by-target` fail `LossCommitOverwrite/PinsExact`. `record-conflict` fails `RecordsExact`. | Two historical pins on the same host at different positions. A follower restarts before learning the conflict. |
| Each classified append follows its applied predecessor | `unapplied-predecessor` and `reuse-intent` fail `LossPhases/Assigned` | One two-phase schedule with a barrier overwriting an uncommitted confirmation. |
| Restart preserves the applied grant and its last known clock floor | `lose-sample`, `torn-row` and `lose-pending` fail `LossReplay/GrantRecovered`. | Voter 3 restarts before or after applying the second grant. A missing second sample keeps the first floor. |
| Clock catch-up cannot fund a wait | `first-cutoff`, `count-catchup` and `keep-anchor` fail `FullWait`. `lose-pending` and `count-catchup` also fail `LossReplaySafety/Guarantee`. | The safety cases reach a durable majority while the execution is live. Using only the first sample can shorten the wait even if the host has stopped. |
| An append uses a current preflight | `reuse-sample` and `reuse-slot` fail `SampleBound`. | A clock break changes only the generation. Reusing the intent changes both phase and predecessor. |
| A retry cannot use the barrier receipt or skip conflict apply | `short-receipt` fails `ExactCredits` and `LossReplaySafety/ExactCommit`. `unapplied-predecessor` and `reuse-intent` fail `Assigned`. | At the first commit attempt only voter 2 has stored the new intent. |
| Only application at the pinned position resolves the old confirmation | `volatile-pin` and `forget-overwrite` fail `PinsExact`. `record-conflict` fails `RecordsExact`. | Restart on either side of the successor's barrier write. The retry follows local application of the conflict. |
| The old voter cannot sign a third grant from a cached round | `stale-sign` fails `LossTurnover/FreshRequiresContact` | A one-way cut and higher peer terms leave only the receiver's own match. |
| Delayed grants keep their request and original deadline | `accept-stale-grant` fails `GrantRequestExact`. `receipt-deadline` fails `OriginalDeadline`. | The second grant arrives after both elections and is replayed after the third request. |
| Fresh loss observes both local waits and the applied intent | `skip-install-wait` fails `InstallationWait`. `ignore-grant-cutoff` fails `LocalCutoffWait`. `confirm-before-apply` fails `Assigned`. | Absolute samples check both orders of application and installation. An early admission can violate a wait even when the host has stopped. |
| Fresh loss covers every protected run | `first-run`, `partial-inventory`, `skip-install`, `revision` and `old-cutoff` fail `LossSampleStop/Stopped` | Two protected runs with different waits, one unprotected run, complete or incomplete inventory. |
| A sample still names the current clock and log state at append | `origin`, `continuity`, `term` and `predecessor` each fail `LossSample/Bound` | One intervening change with an outstanding sample. These mutations show stale authorization. Both protected runs can already have stopped. |
| Confirmation follows its own applied intent | `changed-operation`, `changed-term` and `displaced-intent` each fail `LossSample/Bound` | Two operation identities, one pending intent and a new sample before confirmation. Commitment at each application is an input. |
| A host acquiring a vote cannot be declared lost | `skip-proposal-role` fails `LossSample/Bound` and `skip-role` fails `LossSample/Eligible` | Role changes before append or before application. The role is an input to this check. |
| Credit preserves the exact durable match, checkpoint and term | `index-match`, `unbound-checkpoint` and `stale-match` fail `PrefixMatchRun/Inv` | Base and one-step induction over logs of length at most two, terms 1–2, two checkpoints, one receipt and one credit. The credit is compared with an identity the action supplies. Quorum aggregation and Raft election safety are separate inputs. |
| Receipt production records the bytes and storage term that existed when sent | `send-undurable` fails `PrefixMatchRun/Inv` | One sender and one receipt. Distinct-voter quorum calculation is a store input. |
| The durable term floor gates writes | `stale-store` fails the term-floor clause of `PrefixMatchRun/Inv` | Admission obligation, checked only as that clause in the single-sender model. |
| An overwritten loss affects only its exact applied position | `forget-overwrite`, `index-commit`, `release-neighbor` and `revoke-conflict` fail `AdjacentApplyRun/Inv` | Base and one-step induction for one replica, one watched position and one pin, logs of two positions after an arbitrary checkpoint (three in the unmutated `AdjacentApplyThree*` checks). The committed prefix is an input. Several simultaneous pins are not checked. |
| A committed notification must belong to the same checkpoint | `unbound-learn` fails the checkpoint clause of `AdjacentApplyRun/Inv` | Admission obligation. The applied model retains the incoming checkpoint. The mutation runs at two positions only. |
| The applied cut-off is local to the leader that signs, and a host stamp is not a controller anchor | `follower-sign` and `host-stamp` fail `LossDrain/Guarantee` | Same bounds as the `LossDrain` row above. Exact consensus sequencing is a store obligation. |
| Successive promises exclude staged loss through the physical stop tail | `unscaled`, `pin-on-commit`, `commit-unmatched` and `volatile-reservation` fail `RepeatedCarry/Guarantee` | Two voters, one target, one loss slot; commitment is one action requiring both stores. The mutations run at the fixed rate extremes; the scheduled soak runs only the unmutated check with independent rates. |
| An offer and partial acknowledgments leave ordinary deadlines in force | `commit-arms` and `partial-ack` fail `MaintenanceInstall/LeaseUnchanged`. `ignore-tail` fails `Guarantee` after activation. | One controller, two hosts, one offer, unit clocks, nine ticks, atomic commitment. `LeaseUnchanged` constrains only states before both preparation acknowledgements. The all-host preparation boundary is the models' interpretation of phase 1 item 10, awaiting the owner. |
| Arming needs current-offer preparations, and an inherited hold survives turnover | `replay-ack` fails `MaintenanceRaftTiming/ExactInstallation`. `forget-inherited-hold` and `unscaled-maintenance` fail `Guarantee`. | Two hosts, rates 1–2, two offers, atomic commit and apply. `ExactInstallation` constrains states after arming only. `replay-ack` counts a replaced offer's stored preparation; no delivered acknowledgement is replayed. Transport integration remains open. |
| A planned shutdown needs sufficient time under all exact installation replies | `missing-shutdown-ack` and `expired-shutdown-ack` fail `SafePlannedShutdown` in both maintenance models | Planning and availability obligation. An unplanned crash is separate. Real delivery and exact installation proof production remain implementation obligations. |
| A fresh loss drains both grant kinds and cannot cross maintenance activation | `renew-clears-maintenance`, `omit-maintenance-check` and `activation-crosses-loss` fail `MixedAuthority/Guarantee`. | Two voters, one target, fixed rate extremes. Activation and loss commitment are single actions; the all-host activation rule is taken from `MaintenanceRaftTiming`, not composed with it. |
| Contact needs a new round and expires from the original outstanding request | `receipt-clock`, `replay-contact` and `reuse-round` fail `FreshContactSafety/FreshBound`. | Directed two-voter paths, term or origin reset, and delayed proof. |
| Prefix probes and ordinary retries preserve the deferred suffix identity | `probe-acks-loss` and `stale-retry` fail `FreshContactSafety/ExactMatch`. | Deferred suffixes emit no match. Current retry must actually store before it produces one. |
| A deferral drains under bounded service and a stable quorum | `serialize-probe` and `ignore-fresh` fail `FreshContactProgress/Progress`. | Fair-cycle counterexamples from stabilization in a fixed two-voter group. Nothing is checked about progress under arbitrary message delay. |
| Grant deadline uses its send timestamp | `receipt-clock` fails `DelayedGrant/Guarantee` and `OrdinaryRenewal/Deadline` | Raft schedule and exhaustive bounded fixed-epoch receipt. Cross-incarnation receipt and replay remain pending. |
| Ordinary renewal signs only a current-term applied grant in the pinned configuration | `ignore-effective` and `sign-inherited` fail `OrdinaryRenewal/Certified` | Exhaustive bounded check given consensus commit and election inputs. Witnesses reach changed membership with a grant in flight, restart, and same-request retry under a new term. Native wire and durable apply checks remain required. |
| The wire leader signs only a grant in its own term | `sign-inherited` sends the inherited grant on `InheritedGrant` and fails `OwnTermGrant` | Scripted check; the successor applies the inherited grant and sends nothing. `OwnTermGrant` also holds on the other grant schedules. |
| Majority contact when a grant is sent, at clock-reading granularity | `stale-sign` removes `FreshMajority` and fails `StaleGrant/NoIsolatedGrant` | Scripted check: a leader whose acknowledgements predate its current clock reading sends no grant. `SameTickGrant` witnesses that a cut within the acknowledgements' reading is not distinguished, and `StaleGrant/stale-sign/pass` and `SameTickGrant/pass` hold `Guarantee` through delivery of the isolated grant. `GrantRace/NoRenewal` witnesses that a fresh grant still renews. No unrestricted two-voter grant check, no freshness bound and no `OrdinaryRenewal` composition; the [signing contract](refinement.md#commit-and-signing) item 6 carries them for implementations. |
| Voters refuse stale-term AppendEntries | `stale-append` fails `DeposedHeartbeat/Guarantee` | Scripted witness with two leaders locally active and a renewal opened by the deposed leader. |
| Current-term prefix commit needs a majority | `commit-minority` fails `MinorityCommit/Guarantee` | Scripted witness. Up-to-date elections, log matching, durable votes ordered by leadership identity and current-leadership commit supply the kernel projection. The [mapping to OpenRaft](refinement.md#mapping-model-terms-to-openraft-leadership) is reasoned. |
| Rate, wake error and supervisor latency are charged | `short-wait`, `no-step`, `no-latency` fail `HostTiming/Guarantee` runs. `one-unit-short` fails `TimingBound/SafeRelease`. | Ordinary loss wait is inductive on both timing lattices. Promise hold is separately inductive for the wide lattice. Native rate/error bounds remain assumed. |
| Watchdog and pause have outer deadlines | `late-watch`, `sleep-stalls-watch` fail `HostTiming/Guarantee` runs | Common-clock safety proven by finite induction given bounded physical progress. Native completion bounds assumed. |
| Resume is gated and cannot execute on expired authority | `unsafe-wake`, `resume-expired` fail `HostTiming/Guarantee` runs | Proven by finite induction for one fixed grant. Epoch and revocation behavior on ordinary host readmission remains pending. |
| Voter persists surrender across restart | `repeat-surrender` and `forget-surrender` fail `RecoveryProofSafety/Guarantee` and `RecoverySingle/SingleRecovery`. `forget-pledge` fails `RecoveryContestSafety/SingleRecovery`. | The older proof checks exclusive surrender by induction. The bounded contest checks the protocol with one-way conversion and assumes the stable four-voter cut. |
| Recovery requires every survivor's surrender and timed drain | `missing-reply` and `skip-recovery-wait` fail `RecoveryProofSafety/Guarantee`; `missing-reply` also fails `RecoveryCrashSafety/Guarantee`, `RecoverySingle/SingleRecovery` and `RecoveryCrash/SingleRecovery` | Proven by finite induction over candidate-local elapsed clocks and a separate old execution envelope. Under the fixed roster and genuine fences, candidate surrender already cuts the remaining promise quorum. No separate last-reply timer is necessary. `DelayedSurrender` witnesses that behavior. |
| Recovery during joint membership is refused | `joint-recovery` fails `RecoveryProofSafety/Guarantee` and `JointRecovery/Guarantee`. | Unrestricted recovery layer plus scripted wire witness. The protocol refuses joint recovery. |
| An intentionally false fence can leave the old workload running | `false-list` fails `RecoveryProofSafety/Guarantee`, `FalseList/Guarantee` and `ExceptionTwo/NoDuplicatePhysical`. | Unrestricted recovery-layer failure and scripted physical overlap. Authentic physical fencing is assumed for correct-list safety. |
| Recovery selects the complete frozen log and snapshot base with the greatest full OpenRaft log ID | `term-then-index`, `index-only` and `highest-applied` fail `AcknowledgedWriteSurvives` in `RecoveryLogOrder` or `RecoveryFrontier` | Scripted log histories. Durable recovery replay and new-group admission remain implementation obligations. |
| Return raises incarnation, cleans and promotes | `NoReturnedVoter` is a reachability target | Scripted witness. Committed admission is an assumed boundary. |

### Bounded loss composition

| Guard | Model check |
| --- | --- |
| Fresh loss drains the latest applied renewal and the physical stop tail | `old-cutoff` and `omit-tail` violate `ReplacementAfterDrain` after applying loss and authorizing a replacement. |
| A successor waits from installation when its local sample predates an earlier issuer’s grant | `skip-install` violates `MajorityAfterDrain` after the deposed issuer signs and before the original stop tail drains. `NoDeposedGrant` reaches replacement with the guard in place. |
| A pin blocks a new promise for its target, including continuation after ordinary expiry | `promise-ignores-pins` violates `MajorityAfterDrain` after a pinned voter joins a second promise round. `NoPinnedPromise` and `NoChainedPromise` reach replacement after a refusal and a legal continuation, respectively. |
| A live promise reservation defers new durable loss storage for its target | `ignore-reservation` violates `ReplacementAfterDrain`. Each of the two blocking sets is atomic. Earlier reservations persist through their tails. |
| Commitment requires fresh exact-slot matches from distinct voters after election | `minority-commit` violates `CompletedExactCommit`. Each loss voter writes independently. A current-term barrier and its exact prefix are abstracted into current-term match evidence. |
| A stored confirmation pins its slot until local apply covers it | `volatile-pin`, `drop-overwritten-pin` and `snapshot-drops-history` violate `CompletedPinsExact`. The loss and replacement complete while the affected voter still owes application of the slot. |

`LossComposition` checks each intermediate state in the unmutated model.
The diagnostic configuration restricts each search to the paths relevant
to its guard or reachability target. The two majority-safety mutations fail
at the first durable loss majority.
Separate diagnostic runs reach replacement authorization for every
mutation and every reachability witness. See the
[refinement boundary](refinement.md#bounded-loss-composition).

The old accepted-ID and commit-time term, phase, revision and expiry
checks disappeared with the commit oracle. Raft term and prefix identity
replace a second lease-level vote identity. Replay of a fixed send-time
deadline does not change it, so a sequence high-water rule is unnecessary
for that isolated property. The current model does not check all uses of
a request sequence, a readmission epoch, receipt of a promise for an old
incarnation, or replay across workload generations.

A fixed, authenticated fenced roster is an input to the recovery proof.
The numeric half-listed check was replaced by the condition that fewer
than a blocking set remain after candidate self-surrender. Permission
to initiate recovery without a viable majority remains operator policy.

| Assumed or pending guard | Named implementation test |
| --- | --- |
| Frozen log rank and integrity | Recover when a survivor stored an acknowledged write but missed its commit notification. Include a stale reply and a competing tail with a greater index but lower full log ID. Replay the complete log and snapshot base with the greatest full log ID and preserve the acknowledged write. |
| Leadership identity, prefix, durable vote and authenticated configuration evidence | Exercise stale AppendEntries and votes, a rejection by a greater leadership identity, batched conflicting suffixes, duplicated acks and a durable vote after restart. |
| Challenge epoch/incarnation and revocation readiness | Replay valid old authority across readmission and inject a delayed revocation. Keep execution and mesh fenced until the exact new position is applied. |
| Physical fencing and new-group configuration | Reboot an isolated listed node and then try actual admission. Verify it retains no old-epoch authority or writable storage attachment. |
| Proposal anchors after reboot and latest applied grant | Reboot/replace leader during a grant, renew again, then request loss. Assert no append before the latest allowed cutoff, including maintenance. |
| Wake/suspend/rate/error/stop bounds | Measure independent physical timestamps from grant send through final instruction under sleep, clock discontinuity and a hung daemon. |
| Majority-proof freshness in the implementation | Delay and reorder quorum replies with directional partitions. Check that stale observations expire and that continuous fresh contact drains existing reservations. |

Some protocol guards still lack a concrete `Guarantee` mutation. The [review ledger](review-ledger.md) lists the exact missing coverage.

## Iteration 6 boundary checks

| Guard or mechanism | Evidence or why an independent mutant is not present |
| --- | --- |
| Committed result and scope belong to the same epoch/index | `DecisionRefinement` projects arbitrary local commit, abort and apply. `wrong-key-apply` violates retention. A wrong-key commit mutant still needs exact-entry wire evidence. |
| Local overwrite alone does not retire the logical decision | `OverwrittenMinority` now passes projection. `forget-on-overwrite` checks physical retention. The logical-abort guard is tied to committed evidence, with full wire certification still open. |
| Joint commit counts both lists | `JointBlocking/joint-old-only` and `JointTiming/only-old` reach `Guarantee`. Final sealing in the wire remains open. |
| Joint reservation covers physical time on independent clocks | `JointTiming/unscaled` reaches `Guarantee`; repeated signatures and changes of clock origin require a further composition. |
| Cross-epoch approval is allowed only with both lists authenticated | `RecoveryJointInduction` uses that evidence as an input. `joint-recovery` on the unknown-roster model deliberately bypasses it and fails `Guarantee`. No wire producer of the authenticated cut is modelled. |
| Epoch, incarnation, generation and revocation readiness on the receiver | Four `EpochAdmission` mutations reach `Guarantee`. Authentic issuance, installed generation uniqueness, and native cleanup are inputs. |
| Deferred suffix excludes same-target writes | `AdapterAdmission/write-held` fails `Exclusion`. `JointBlocking` and existing Raft promise-gate mutations cover workload safety. |
| Held suffix does not block unrelated admissions or probes | `AdapterAdmission/serialize-probe` fails `IndependentProgress`. This is an enabledness obligation. Scheduling and real OpenRaft retry are separate. |
| Replayed vote and covered-snapshot fast paths still check authority | The `vote` and `covered-snapshot` mutations in `AdapterAdmission` fail `FenceReplies`. Inspect the real reply paths with a current fence or surrender after prior success. |
| Frozen log and snapshot integrity and membership evidence | `RecoveryLogOrder` and `RecoveryFrontier` check bounded ranking and membership histories. Native consistency tests are named in the refinement contract. |
| Distinct packet identities | Voter evidence is a set. Exact duplicate IDs cannot contribute twice. Network replay across packets with changed epoch, round, and incarnation still requires a wire refinement. |
| Progress beyond a retained older log index | A later operation whose prefix includes the held position may stall. A test requiring every later log entry to commit independently would contradict Raft prefix ordering. |

### Guards outside the mutation surface

The following are distinct remaining reasons for an absent mutation.
They are inputs, choices of model bounds, or named gaps. They do not
count as passed guard checks.

| Guard family | Reason and closure check |
| --- | --- |
| Step limits, horizons, chosen roster sizes, source-state generators | These specify the finite experiment. Removing them changes the domain rather than deleting a protocol rule. |
| Packet present, directed link delivers, process is up, and message kind matches handler | These specify the transport/process fault model. Check duplicate and delayed authenticated packets separately at the receiver boundary. Forgery and key rollback are outside this model. |
| Sender/candidate term monotonicity and equality, first vote, candidate status, last log freshness, exact prefix/hash match | The executable subset implements these Raft checks. The store harness must test divergent suffixes, higher-term rejection, retry of a prior granted vote, restart and leader takeover. `stale-append` only mutates follower append validity; the other checks are not independently certified here. |
| Indices in range, advance-by-one application, committed prefix cannot be overwritten, entry terms and current-term commit | These encode the exact-entry Raft contract for the small proof. Removing a range check can produce an undefined state. Removing the current-term rule needs a wire test with an inherited conflicting prefix beyond the existing checks. |
| Lease entry starts after the local applied prefix; destination differs from the original; grant request present and assignment matches | The current wire uses one protected assignment generation. Tests with repeated grants, conflicting assignments, previous-incarnation requests and repeated replacement are needed to distinguish these conjuncts individually. |
| Same stored scope, same challenge/view receipt, membership of signer and seal/no old reservation | Kernel scope and seal mutations cover aggregate safety. Final wire sealing and term-bound configuration certificates remain pending. A real vote/append must use the entry's effective lists at the actual index. |
| Promise is fresh at use and host is still running | Kernel live-carry mutation covers fresh carry versus restart. Wire request freshness, late packets across reboot and repeated challenges still need a pending renewal model. Duplicate counting is excluded by set representation. |
| Exact recovery candidate identity, genuine fencing and union snapshot currency | Recovery mutations isolate durability, exclusivity, complete survivor evidence and elapsed drain. The authenticated union and genuine physical fence are protocol inputs. Test independently that snapshot provenance matches the old epoch and committed union. |
| Rejoin phase, one installed revocation position, and immutable admitted identity | `EpochAdmission` distinguishes the four receiver rules. Re-enrollment authority, cleanup, durable rollback resistance and real workload generation uniqueness are assumptions with named supervisor/store tests. |
| Controller or host clock bound, watchdog scheduling, sleep counting and stop latency | Timing sweeps and mutants cover reduced domains. Hardware must validate rate, wake error, clock origin, physical stop, and progress during process failure. A false measured bound is an environmental violation rather than a controller guard. |
| Local matching key before abort/apply and exact already-covered snapshot identity | The selected-slot proof now admits unrelated-key apply attempts and checks refusal. The adapter checks authority after fencing. Actual duplicated snapshot payload/index evidence still needs an integration test. |

## Iteration 7 evidence corrections

- Recovery now checks the cut at self-surrender. Old activity depends on a
  separate renewal action whose signers exclude durably pledged and truly
  fenced voters. In `RecoveryWeakCut/ignore-cut`, enough old signers
  remain to extend the lease and violate `Guarantee` after the drain.
  The false-list mutant leaves a listed voter alive, and the unknown-joint
  mutant bypasses refusal with an omitted roster. Neither changes the
  definition of physical execution. The on-wire roster certificate is open.
- `DecisionRefinement/wrong-key-apply` violates `Persistence` when an apply
  at an unrelated key releases the selected pin. Exact matching-prefix
  acknowledgements remain assumptions in this local abstraction.
- `RetryLaterIndex` checks abort, renewal and a later replacement while the
  first voter's pin persists. `UnsealedFinal` witnesses a missing seal
  refusal and stores from a new-only quorum. `MembershipTurnover` checks
  activation separately, with atomic matches. Wire seal verification
  remains open.
- One-short diagnostics pass both promise clocks. Unscaled holds fail.
  The chosen bound is sufficient at this resolution and has no demonstrated
  tightness. Reducing the real bound is outside the checked contract.
