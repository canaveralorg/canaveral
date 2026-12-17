# Two-voter promise continuation

[TwoVoterPromises](TwoVoterPromises.tla) covers the continuation half of
Phase 1 proof 7. Two workloads start with ordinary authority on distinct
hosts. Each host can reach its own voter when that voter is up. A cut
divides the voters and a heal reconnects them. Both transitions can
interleave independently with every step, including between durable
reservation and reply.

The model has 21 schedules, a maximum of 31 scheduled steps plus two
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

## What TLC checks

| Property | Check |
| --- | --- |
| `DeadlineSound` | Compare the installed deadline with one computed independently from durable replies matching the live execution's current challenge and original send stamp. Execution authority ends at that deadline. |
| `NoRevival` | An execution stays fenced after expiry or a host clock break, even if an old reply arrives. |
| `NoLossWithHold` | At loss commit, neither voter owes an undrained reservation for that target. The accounting survives a lost local hold and restarts the full wait after a clock break. |
| `NoDuplicate` | For each workload, count live `(host, generation)` pairs, including the original's physical stop tail. |
| `SplitProgress`, `PinProgress` | At the end of the timely-delivery schedules after a sustained split, both workloads have extended twice without a pin, or only the pinned workload has stopped. The unrelated workload continues. |

With no pin, both original executions are still running at tick 7, after
the initial grant and first promise would have expired. The schedule
attempts loss and replacement for both hosts and reaches neither. In the
pin schedules, the target is down at tick 4 and its peer is running on
its own promise. One schedule pins the target only at its reachable
voter and another pins it at both voters. These are bounded progress
checks under timely delivery. They establish no eventual-delivery or
fairness property for arbitrary faults.

The model assumes authenticated correspondence between a reply and its
issuer. It assumes fault-free ticks on each continuous clock and one tick
of physical stop tail. The reservation and pin updates are atomic. These
are inputs to the check. The model cannot create two replacements for a
workload or change a replacement's identity, so exclusivity between
replacements holds by construction. The original-versus-replacement check
is exercised by both overlapping-execution mutants. Replacement after a
loss abstracts the placement and mesh gates, which are outside this model.

## Mutations and witnesses

| Removed or changed guard | TLC result |
| --- | --- |
| `wrong-target`, `wrong-incarnation`, `wrong-execution`, `wrong-installation`, `wrong-epoch`, `wrong-activation`, `old-boot`, `old-challenge`, `wrong-send` | Each lets a reply extend authority past its valid deadline. `DeadlineSound` fails. |
| `reply-before-durable`, `receipt-clock`, `late-stop` | `DeadlineSound` fails for each. |
| `revive-stopped` | `NoRevival` fails. |
| `loss-over-hold`, `promise-over-pin`, `forget-hold`, `no-rebase`, `commit-with-one-pin`, `commit-without-pins` | Each permits loss while a voter still owes a hold. `NoLossWithHold` fails. |
| `skip-original-drain`, `replace-before-loss` | `NoDuplicate` fails. |
| `global-pin` | `PinProgress` fails because the second workload also stops. The [safety-only configuration](TwoVoterPromisesSafety.cfg) exhausts all states with all four safety properties intact. |
| `accept-expired` | All checks pass. An expired deadline cannot extend a live execution's deadline, and the live check still prevents revival. |
| `reserve-without-clock` | All checks pass. The model still counts conservative holds and rebases them before releasing them. It does not derive sound holds from an unqualified real clock. |
| `reserve-with-fresh-contact`, `rebase-retry` | All checks pass. Extra holds or refreshed holds may delay loss after healing. These schedules do not establish a general progress bound for that case. |
| `reserve-after-loss` | All checks pass. The old execution is already fenced after a valid loss in this model. |
| `commit-during-split` | All checks pass. Both exact pins and the stop and hold checks still protect safety. Raft majority reachability is a protocol premise. |

The witness checks deliberately deny each state below. TLC finds a trace
to every state on the unmutated model.

| Witness | State reached |
| --- | --- |
| `NoBothContinue` | Both hosts have extended twice with no pin or replacement while the same split is still active. |
| `NoPinnedStops`, `NoSinglePinStops` | Only the target stops, with its pin at both voters or only at its reachable voter. |
| `NoLostReplyRetry`, `NoReorderedReply`, `NoLateReply` | A fresh reply is recovered and repeated after a drop, an earlier reply arrives after a newer one, and a reply beyond its send deadline leaves the stopped execution down. |
| `NoDurableRetryAfterCrash`, `NoVoterRetry` | The voter crashes before the write and retries, or crashes after the write and returns the durable reply. |
| `NoReplyAcrossHostRestart`, `NoReservedReplyAcrossHostRestart` | A reply to the old boot is ignored after a restart on either side of reservation. |
| `NoReplyAfterHostClockBreak` | A reply from the previous clock origin leaves the fenced execution down. |
| `NoDrainThenReplace` | The pair splits and heals. A held promise defers loss at tick 4. Loss and replacement occur after the hold drains at tick 7. |
| `NoClockDrainThenReplace` | A clock break at tick 4 defers loss until the full rebased hold drains at tick 10. |

With the repository-pinned TLC, Java 21, two workers and a 2 GiB heap,
the unmutated configuration exhausted 2,300 distinct states. On a
local arm64 Mac, the new proof took 0.5 seconds, the 29 mutation runs
took 13 seconds, and the 13 witness runs took 6 seconds.

The runtime still needs the actual admission and authenticated transport
bindings, durable write/reply ordering, supervisor enforcement and
mixed-version handling. Native lab runs must measure drift, suspend,
restart and physical stop, and demonstrate both continuations and
target-specific blocking across a real two-sided partition. Recovery
seeding and return are covered elsewhere.
