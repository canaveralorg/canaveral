# Two-voter promise continuation

[TwoVoterPromises](TwoVoterPromises.tla) covers the continuation half of
Phase 1 proof 7. Two workloads start with ordinary authority on distinct
hosts. Either voter can stage a request for either host and deliver the
reply while connected. During a split each host reaches only its own
voter. The cut and heal can interleave with every scheduled step,
including between durable reservation and reply.

The model has 24 schedules, a maximum of 31 scheduled steps plus two
network changes, and ticks from 0 to 10. An ordinary grant expires at
tick 3. A promise gives five ticks from its send stamp, and a reservation
lasts six ticks from the durable write to cover the physical stop tail.
The ordinary authority is already committed and D115 failover is already
enabled. Each run has one stable pair, one activation and one OpenRaft
leadership `(term, node)`. An earlier activation appears in a cached
reply. The run does not change membership or elect a leader.

The reply echoes the host's challenge, boot origin and send time, as
well as the installation, epoch, activation, target incarnation and
execution generation. The host tracks its current challenge. An old
packet can survive a dropped reply, a new challenge, or a host or voter
restart. A restart of the host contact process leaves the supervisor's
existing deadline in force. A host clock break fences that execution.
Voters keep durable reservations through restart and clock uncertainty
and restart the full hold at the first trustworthy reading.

Each voter checks holds for the loss target and, in the same step, stores
the pin and records an acknowledgement for the exact entry. The
acknowledgements are tracked separately from the pins. Commit uses the
acknowledgements, including ones sent before a voter restart. The model
combines commit and contiguous apply into a single step.

## What TLC checks

| Property | Check |
| --- | --- |
| `DeadlineSound` | A running execution has time left on its installed deadline. The physical stop tail starts at the actual stop. |
| `BindingPolicy` | The installed deadline cannot exceed the reference deadline computed using the intended acceptance rule. This checks binding policy against mutations of the receiver. |
| `PromiseBacked` | For every executing host with a deadline beyond ordinary authority, at least one voter owes a hold for that target through the installed deadline plus the physical stop tail. This uses the voter obligations and does not consult the receiver's binding predicate. |
| `NoRevival` | An execution stays fenced after expiry or a host clock break, even if an old reply arrives. |
| `NoLossWithHold` | At loss commit, neither voter owes an undrained reservation for that target. The accounting survives a lost local hold and restarts the full wait after a clock break. |
| `NoDuplicate` | For each workload, count live `(host, generation)` pairs, including the original's physical stop tail. |
| `SplitProgress`, `PinProgress` | At the end of the timely-delivery schedules after a sustained split, both workloads have extended twice without a pin, or only the pinned host's protected workloads have stopped. The unrelated host continues. |

With no pin, both original executions are still running at tick 7, after
the initial grant and first promise would have expired. The schedule
attempts loss and replacement for both hosts and reaches neither. In the
pin schedules, the pinned host's protected workloads are down at tick 4
and its peer is running on its own promise. One schedule pins the target
only at its reachable voter and another pins it at both voters. The split
blocks cross-side staging and receipt, fresh majority contact and loss
commit. It leaves local promise steps available and abstracts delivery of
loss entries to local voters as scheduled actions. Progress assumes
timely delivery of same-side replies and no fresh majority evidence
during the promise rounds. The witnesses establish no delivery or
fairness property for arbitrary partitions.

The model assumes authenticated correspondence between a reply and its
issuer. It assumes fault-free ticks on each continuous clock and one tick
of physical stop tail. The reservation and pin updates are atomic. These
are inputs to the check. The model cannot create two replacements for a
workload or change a replacement's identity, so exclusivity between
replacements holds by construction. The original-versus-replacement check
is exercised by both overlapping-execution mutants. See the
`duplicate-receipt` mutation in [LossCommit](LossCommit.tla) for exact
commit evidence, and [LossCutoff](LossCutoff.tla) for the cutoff and mesh
gates that precede replacement.

## Mutations and witnesses

| Removed or changed guard | TLC result |
| --- | --- |
| `wrong-target`, `wrong-incarnation`, `wrong-execution`, `wrong-installation`, `wrong-epoch`, `wrong-activation`, `wrong-send` | `BindingPolicy` fails for each. Each also fails `PromiseBacked` in the safety-only configuration because its cached reply has no hold for the resulting deadline in the current target context. |
| `old-boot`, `old-challenge` | `BindingPolicy` fails. Both pass the safety-only configuration. On the shared model clock their reservations still cover the installed deadline. |
| `reply-before-durable`, `receipt-clock`, `wrong-send` | `PromiseBacked` fails. The cached wrong stamp in this schedule has no matching hold for the resulting deadline. |
| `late-stop` | `DeadlineSound` fails. The late stop also moves the end of its physical tail later. |
| `revive-stopped` | `NoRevival` fails. |
| `loss-over-hold`, `promise-over-pin`, `forget-hold`, `commit-with-one-pin`, `commit-without-pins`, `peer-hold-skip`, `volatile-pin` | Each permits loss while a voter still owes a hold. `NoLossWithHold` fails. |
| `no-rebase` | `NoLossWithHold` fails against the full rebased obligation required by D113. [PromiseTiming](PromiseTiming.tla) checks the timing bound for a qualified hold. |
| `skip-original-drain`, `replace-before-loss` | `NoDuplicate` fails. |
| `global-pin` | `PinProgress` fails because the unrelated host's workload also stops. The [safety-only configuration](TwoVoterPromisesSafety.cfg) exhausts the states with the physical safety properties intact. |
| `accept-expired` | All checks pass. An expired deadline cannot extend a live execution's deadline, and the live check still prevents revival. |
| `reserve-without-clock` | All checks pass because the model still supplies a conservative obligation and rebases it before release. D113 requires a qualified sample to reserve, and [PromiseTiming](PromiseTiming.tla) assumes qualified clocks when deriving the hold. The passing mutation gives no basis to issue a promise while the clock is uncertain. |
| `reserve-with-fresh-contact`, `rebase-retry` | All checks pass. Extra holds or refreshed holds may delay loss after healing. These schedules do not establish a general progress bound for that case. |
| `reserve-after-loss` | All checks pass. The old execution is already fenced after a valid loss in this model. |
| `commit-during-split` | All checks pass. Both exact pins and the stop and hold checks still protect safety. Raft majority reachability is a protocol premise. |

The witness checks deliberately deny each state below. TLC finds a trace
to every state on the unmutated model.

| Witness | State reached |
| --- | --- |
| `NoBothContinue` | Both hosts have extended twice with no pin or replacement while the same split is still active. |
| `NoPinnedStops`, `NoSinglePinStops` | Only the pinned host's protected workloads stop, with its pin at both voters or only at its reachable voter. |
| `NoLostReplyRetry`, `NoReorderedReply`, `NoLateReply` | A fresh reply is recovered and repeated after a drop, an earlier reply arrives after a newer one, and a reply beyond its send deadline leaves the stopped execution down. |
| `NoDurableRetryAfterCrash`, `NoVoterRetry` | The voter crashes before the write and retries, or crashes after the write and returns the durable reply. |
| `NoReplyAcrossHostRestart`, `NoReservedReplyAcrossHostRestart` | A reply to the old boot is ignored after a restart on either side of reservation. |
| `NoReplyAfterHostClockBreak` | A reply from the previous clock origin leaves the fenced execution down. |
| `NoDrainThenReplace` | The pair splits and heals. A held promise defers loss at tick 4. Loss and replacement occur after the hold drains at tick 7. |
| `NoClockDrainThenReplace` | A clock break at tick 4 defers loss until the full rebased hold drains at tick 10. |
| `NoPeerHoldDrain` | Both voters reserve for host 1 before the split. After healing, voter 2 still defers the loss after voter 1 drains. Commit follows at tick 7. |
| `NoSharedVoterPin` | Voter 1 defers the pin while it holds for both targets. It stores the pin for host 1 as soon as that host's hold drains, while its cross-host promise keeps host 2 running. |
| `NoRestartedPinCommit` | A voter that acknowledged the loss restarts. Its durable pin refuses a new promise before the previously acknowledged loss commits. |

With the repository-pinned TLC, Java 21, two workers and a 2 GiB heap,
the unmutated configuration grew from 2,300 to 3,177 distinct states.
On the local arm64 Mac the focused proof took 0.49 seconds before the
review and 0.41 seconds after it. The focused mutation run went from
12.59 to 13.55 seconds and the witness run from 5.80 to 6.82 seconds.

## Requirements for the runtime PR

1. One promise suffices only when its scope is a single non-joint list
   of exactly two voters matching the host's applied roster. For joint
   membership, use the separate D112 thresholds for the exact old and
   new lists. Reject mismatched scope and keep larger rosters out of the
   single-promise path.
2. A voter accepts an unsealed applied activation it belongs to. During
   joint membership it can accept either applied activation it belongs
   to, and hosts count replies separately per list. The host checks that
   the reply activation matches its request. The final configuration
   needs the old scope sealed after its holds drain. A joint
   configuration never rolls back to the old list. Rollback could bypass
   a hold issued by an incoming-only voter.
3. Count durable acknowledgements for the exact loss log entry. Persist
   the pin before acknowledging and release it only on contiguous
   committed apply at the pinned index, whichever entry commits there.
   Retain the pin through time, restart, local overwrite and leader
   changes. A successor repeats the installation wait for a fresh loss.
4. Use one target key for the request, reservation, pin, cutoff and
   supervisor execution set. Keep holds per target and retain every
   undrained hold.
5. Check the target's hold and store its pin in one transaction at each
   voter, including the leader's own copy. A voter refuses new reservations
   for a pinned target inside the reservation transaction. It replies only
   after the reservation's SQLite FULL commit. A retry of the same
   challenge returns the stored reply without extending the hold.
6. Bind the reply to the challenge, clock origin, send time, installation,
   epoch, activation, incarnation and execution generation. Add the
   generation to `PromiseRequest` or restrict extensions to executions
   whose generation was live at send time. A promise can only extend an
   already-running execution.
7. Use the original host send time for the deadline. A host clock break
   fences the execution.
8. Refuse reservations while the voter clock is uncertain, retain holds
   through restart and restart the full hold, including the stop tail, at
   the first qualified reading.
9. Require failover enabled at bootstrap and already committed ordinary
   execution authority.
10. Exercise repeated splits and heals in the runtime integration tests,
    including delayed replies and holds spanning the cycles. Test
    placement and fencing with several candidate hosts and verify that
    only one execution generation can start. The lab must measure drift,
    suspend, restart and physical stop against the configured bounds and
    demonstrate continuation and target-specific blocking across a real
    two-sided partition.

## Implementation differences to resolve

- The [promise journal](../../store/src/replication/promises.rs) binds
  execution requests to exact applied activations, checks the committed
  execution and bootstrap policy, and keeps the latest receipt after a
  hold drains. Voters must enable lease-aware membership. During a joint
  configuration, admission also requires the committed seal requirement.
  The store refuses new unbound reservations and continues to drain
  persisted unbound holds. Latest replies have individual local Raft
  state rows by target, execution and activation. A reservation updates
  only its reply row, and exact retries do not rewrite reply rows.
  A voter shares its 512 reply rows across all hosts. Rows backed by
  live grants in applied activations retain their reply history. At
  capacity the voter prunes retired scopes and executions and refuses
  new streams if all rows are still needed. It also refuses reservations
  while a membership or control entry is durably present beyond its
  applied prefix.
  Membership append preflight advances the durable hold clock, including
  on a voter that restarted with lease awareness disabled.
- The enrolment channel has a separate `promise_v1` request and reply.
  Hosts can verify a majority of voter attestations per applied list to
  pin its activation without changing existing checkpoint signatures.
  The production voter checks the authenticated host, the applied
  revision and qualified timing. It probes for majority contact in that
  exact configuration for up to two seconds and also checks recent
  authenticated voter contact. A stream coalesces its live hold, keeping
  its older full duration if a later profile supplies a smaller bound.
  The voter caps live streams and retained replies per host across
  incarnations. After contact returns it serves
  eligible exact retries from the journal and refuses new reservations.
  The host-side verifier takes the original challenge and clock sample
  and verifies the raw signed replies against the roster again.
- The live session still needs to record the outstanding challenge,
  retain the activation attestations and let the supervisor apply the
  verified deadline only to a currently running execution. The
  in-process transport fixture checks the exchange over a split and
  restart. It does not substitute for the live-session or native proof.
- Membership application introduces the incoming list's activation at
  the joint entry. Final apply retains it after the retiring list is
  sealed. The store test for a joint checkpoint keeps the assertion
  that abort cannot return to the old list.
  [Membership apply](../../store/src/replication/control.rs)
- Contiguous Raft apply resolves historical pins at the committed
  index, including when a different entry commits there. The model
  has one loss entry per target, so conflicting apply is covered by
  the store and loss pin checks. [Raft apply](../../store/src/raft.rs)
- The voter hold, pin and D115 cutoff now use the same node ID and
  incarnation. The receiving supervisor must bind that exact target
  and execution generation to its already-running execution.
  [Loss history](../../store/src/replication/loss_history.rs)
