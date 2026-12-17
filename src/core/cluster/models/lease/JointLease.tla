----------------------------- MODULE JointLease -----------------------------
EXTENDS LossPins
CONSTANT Mutation
VARIABLE s

Old == {1,2,3}
New == {2,3,4}
Voters == Old \cup New
Epoch == 1
JointIndex == 2
GrantIndex == JointIndex + 1
LossIndex(view) == IF view = "joint" THEN GrantIndex+1 ELSE GrantIndex+2
Cut == <<Epoch, JointIndex, Old, New>>
OtherCut == <<Epoch, JointIndex, Old, {2,4}>>
Joint(q) == CommitQuorum(q, Old, New, TRUE)
Quorum(q, view) == IF view = "joint" THEN Joint(q) ELSE MajorityOf(q, New)

(* Time is in seconds, with a shortened lease and one-second stop tail.
   The joint grant for send 1 was acknowledged at its exact prefix and
   applies at 3. The previously accepted host deadline is 7. *)
Send == 1
Received == 2
GrantApplied == 3
Duration == 10
Freshness == 5
StopTail == 1
Wait == Duration + StopTail
Carry == 10
GrantDue == Send + Duration
Horizon == 26
NoRound == [start |-> 0, replies |-> [v \in Voters |-> "none"], lost |-> {}]
NoLoss == [status |-> "none", origin |-> 0, view |-> "none",
           copies |-> {}, committedAs |-> 0]
ExactSeal(v) == <<v, Cut>>
StaleSeal(v) == <<v, OtherCut>>
OtherEpochSeal(v) == <<v, <<Epoch+1, JointIndex, Old, New>>>>
SealsAt(cut) == {v \in Old: <<v,cut>> \in s.attested}
SlotPin(origin, view) == <<Epoch, LossIndex(view), origin, view, Cut>>
Pin == SlotPin(s.loss.origin, s.loss.view)

Init ==
    s = [now |-> 1, term |-> 1, leader |-> 2, installed |-> 0,
         cutoff |-> [v \in Voters |-> 0], phase |-> "joint",
         signing |-> TRUE, round |-> NoRound, signed |-> FALSE,
         badSignature |-> FALSE, delivered |-> "none", due |-> 7,
         carryDue |-> 0, carryView |-> "none", carryRounds |-> 0,
         reserved |-> [v \in Voters |-> 0], sealed |-> {},
         attested |-> {StaleSeal(1), OtherEpochSeal(1)}, cutTerm |-> 0,
         finalSeals |-> {}, finalTerm |-> 0, earlyFinal |-> FALSE, resumed |-> FALSE,
         loss |-> NoLoss, timed |-> TRUE, snapshot |-> FALSE,
         pins |-> [v \in Voters |-> {}], admitted |-> [v \in Voters |-> {}],
         resolvedThrough |-> GrantIndex, snapshotSeal |-> FALSE, snapshotPin |-> FALSE,
         replacement |-> FALSE, recovered |-> FALSE, badPromise |-> FALSE]

Tick ==
    /\ s.now < Horizon /\ s.loss.status \notin {"committed","recorded"}
    /\ s' = IF s.now+1 = GrantApplied
            THEN [s EXCEPT !.now = @+1, !.cutoff = [v \in Voters |-> GrantApplied]]
            ELSE [s EXCEPT !.now = @+1]

(* One ReadIndex round. Delivery order and loss observations interleave
   with the leader clock. An authenticated reply can be stale by term,
   round identity, or exact configuration. Old counters are represented
   by the set of voters with an observation since the round started. *)
StartRound ==
    /\ s.signing /\ s.round = NoRound /\ s.now < GrantDue
    /\ s' = [s EXCEPT !.round.start = s.now, !.round.replies[s.leader] = "exact"]

Reply(v, kind) ==
    /\ s.signing /\ s.round.start > 0 /\ s.now < GrantDue
    /\ v # s.leader /\ s.round.replies[v] = "none"
    /\ s' = [s EXCEPT !.round.replies[v] = kind]

ObserveLoss(v) ==
    /\ s.signing /\ v # s.leader /\ s.round.start > 0
    /\ v \notin s.round.lost /\ s.now < GrantDue
    /\ s' = [s EXCEPT !.round.lost = @ \cup {v}]

Responders ==
    {v \in Voters:
        /\ s.round.replies[v] \in CASE Mutation = "wrong-term-ack" -> {"exact","term"}
                                      [] Mutation = "other-round-ack" -> {"exact","round"}
                                      [] Mutation = "other-cut-ack" -> {"exact","cut"}
                                      [] OTHER -> {"exact"}
        /\ v \notin s.round.lost \/ Mutation = "ignore-observed-loss"}

Sign ==
    /\ s.signing /\ s.now \in GrantApplied..(GrantDue-1)
    /\ s.term = 1 \/ Mutation = "sign-inherited"
    /\ s.round.start > 0
    /\ s.round.start > Received \/ Mutation = "early-round"
    /\ s.now - s.round.start <= Freshness \/ Mutation = "aged-round"
    /\ CASE Mutation = "old-only-sign" -> MajorityOf(Responders, Old)
         [] Mutation = "new-only-sign" -> MajorityOf(Responders, New)
         [] OTHER -> Joint(Responders)
    /\ s' = [s EXCEPT !.signing = FALSE, !.round = NoRound, !.signed = TRUE,
          !.badSignature = ~(s.term = 1 /\ s.round.start > Received /\ s.now - s.round.start <= Freshness
             /\ Joint({v \in Voters \ s.round.lost: s.round.replies[v] = "exact"}))]

CloseSigning ==
    /\ s.signing /\ s.now >= GrantApplied
    /\ s' = [s EXCEPT !.signing = FALSE, !.round = NoRound]

MaxDue == IF s.carryDue > s.due THEN s.carryDue ELSE s.due

Deliver ==
    /\ s.signed /\ s.delivered = "none" /\ s.now < GrantDue /\ s.now < MaxDue
    /\ s' = [s EXCEPT !.delivered = s.phase,
          !.due = IF Mutation = "receipt-deadline" THEN s.now+Duration ELSE GrantDue]

(* Include every signed grant that the host could have received, even
   when a particular interleaving leaves the reply undelivered. *)
Live == s.now < MaxDue + StopTail \/ (s.signed /\ s.now < GrantDue + StopTail)
Held(v) == s.now < s.reserved[v]
Blocking(q, voters) == q \subseteq voters /\ 2*Cardinality(q) >= Cardinality(voters)

Promise(q, view) ==
    /\ ~s.signing /\ s.now < MaxDue /\ s.now+Carry > s.carryDue
    /\ (s.carryRounds = 0 /\ s.now \in {4,9}) \/
       (s.carryRounds = 1 /\ s.now = 15 /\ view = s.carryView /\
        s.loss.status \in {"pending","overwritten"})
    /\ s.loss.status \notin {"committed","recorded"}
    /\ Blocking(q, IF view = "old" THEN Old ELSE New)
    /\ \A v \in q:
          /\ s.pins[v] = {} \/ Mutation = "ignore-pin"
          /\ view = "new" \/ v \notin s.sealed \/ Mutation = "promise-after-seal"
    /\ s' = [s EXCEPT !.carryDue = s.now+Carry, !.carryView = view, !.carryRounds = @+1,
                      !.reserved = [v \in Voters |-> IF v \in q THEN s.now+Carry+StopTail ELSE @[v]],
                      !.badPromise = @ \/ (\E v \in q: \E p \in s.admitted[v]: p[2] > s.resolvedThrough)]

(* The confirmed joint prefix is a Raft input. A successor needs new
   term-local evidence of that same immutable cut. The old issuance
   refusals survive abandonment; returning to old-only is disallowed. *)
ConfirmCut(q) ==
    /\ ~s.signing /\ s.phase = "joint" /\ s.cutTerm # s.term /\ Joint(q)
    /\ s' = [s EXCEPT !.cutTerm = s.term]

Seal(v) ==
    /\ s.phase = "joint" /\ s.cutTerm = s.term /\ v \notin s.sealed
    /\ Mutation = "seal-before-drain" \/ ~Held(v) \/ s.carryView = "new"
    /\ s' = [s EXCEPT !.sealed = @ \cup {v}, !.attested = @ \cup {ExactSeal(v)}]

Elect ==
    /\ s.now \in {4,9,15} /\ s.term = 1 /\ s.phase # "final"
    /\ s.loss.status \notin {"recorded","conflict"}
    /\ Quorum(s.loss.copies, s.loss.view) => 3 \in s.loss.copies
    /\ s' = [s EXCEPT !.term = 2, !.leader = 3, !.installed = s.now,
             !.resumed = Cardinality(s.sealed) = 1 /\ s.phase = "joint",
             !.sealed = IF Mutation = "unseal-on-abandon" THEN {} ELSE @]

SealProof ==
    CASE Mutation = "wrong-cut-seal" -> SealsAt(Cut) \cup SealsAt(OtherCut)
      [] Mutation = "wrong-epoch-seal" -> SealsAt(Cut) \cup SealsAt(<<Epoch+1, JointIndex, Old, New>>)
      [] OTHER -> SealsAt(Cut)

Final ==
    /\ s.phase = "joint"
    /\ s.cutTerm = s.term \/ (Mutation = "reuse-cut-proof" /\ s.cutTerm > 0)
    /\ s.loss.status \in {"none","overwritten"}
    /\ Mutation = "no-seal" \/ MajorityOf(SealProof, Old)
    /\ s' = [s EXCEPT !.phase = "final", !.finalTerm = s.term, !.earlyFinal = s.now < GrantDue,
             !.finalSeals = SealsAt(Cut),
             !.loss.status = IF @ = "overwritten" THEN "conflict" ELSE @]

ApplyFinal ==
    /\ s.phase = "final"
    /\ s' = [s EXCEPT !.phase = "new",
             !.resolvedThrough = LossIndex("joint"),
             !.pins = IF s.loss.status = "conflict" THEN [v \in Voters |-> {}] ELSE @,
             !.loss = NoLoss]

LocalWait ==
    s.now >= s.installed+Wait /\ s.now >= s.cutoff[s.leader]+Wait

Ready ==
    /\ s.now >= s.installed+Wait \/ Mutation = "skip-install"
    /\ s.now >= s.cutoff[s.leader]+Wait \/ Mutation = "skip-cutoff"

AppendLoss ==
    /\ ~s.signing /\ s.phase \in {"joint","new"} /\ s.loss.status = "none"
    /\ Ready /\ ~Held(s.leader)
    /\ s' = [s EXCEPT !.loss = [status |-> "pending", origin |-> s.term, view |-> s.phase,
                                 copies |-> {s.leader}, committedAs |-> 0],
          !.timed = LocalWait,
          !.pins[s.leader] = @ \cup {SlotPin(s.term, s.phase)},
          !.admitted[s.leader] = @ \cup {SlotPin(s.term, s.phase)}]

StoreLoss(v) ==
    /\ s.loss.status = "pending" /\ s.leader \in s.loss.copies
    /\ v \notin s.loss.copies /\ v \in (IF s.loss.view = "joint" THEN Voters ELSE New)
    /\ ~Held(v) \/ Mutation = "ignore-reservation"
    /\ s' = [s EXCEPT !.loss.copies = @ \cup {v}, !.pins[v] = @ \cup {Pin},
             !.admitted[v] = @ \cup {Pin}]

(* A competing suffix discards local copies without resolving the slot.
   A later final entry at that index may resolve the conflict on apply. *)
Overwrite ==
    /\ s.loss.status = "pending" /\ s.term > s.loss.origin
    /\ s.leader \notin s.loss.copies /\ ~Quorum(s.loss.copies, s.loss.view)
    /\ s' = [s EXCEPT !.loss.status = "overwritten", !.loss.copies = {},
             !.pins = IF Mutation = "drop-overwritten-pin" THEN [v \in Voters |-> {}] ELSE @]

Snapshot(v) ==
    /\ ~s.snapshot /\ ~s.signing /\ s.phase # "final"
    /\ s.loss.status \notin {"committed","recorded"}
    /\ v \in s.sealed \/ s.pins[v] # {}
    /\ s' = [s EXCEPT !.snapshot = TRUE, !.snapshotSeal = v \in s.sealed,
             !.snapshotPin = s.loss.status = "overwritten" /\ s.pins[v] # {},
             !.sealed = IF Mutation = "drop-snapshot-seal" THEN @ \ {v} ELSE @,
             !.pins[v] = IF Mutation = "drop-snapshot-pin" THEN {} ELSE @,
             !.cutoff[v] = IF Mutation = "drop-snapshot-cutoff" THEN 0 ELSE @]

LossQuorum ==
    CASE s.loss.view = "joint" /\ Mutation = "old-only-loss" -> MajorityOf(s.loss.copies, Old)
      [] s.loss.view = "joint" /\ Mutation = "new-only-loss" -> MajorityOf(s.loss.copies, New)
      [] OTHER -> Quorum(s.loss.copies, s.loss.view)

Commit ==
    /\ s.loss.status = "pending" /\ s.leader \in s.loss.copies /\ LossQuorum
    /\ s' = [s EXCEPT !.loss.status = "committed",
             !.loss.committedAs = IF Mutation = "rebind-loss" THEN s.term ELSE s.loss.origin]

ApplyLoss ==
    /\ s.loss.status = "committed"
    /\ s' = [s EXCEPT !.loss.status = "recorded", !.resolvedThrough = LossIndex(s.loss.view),
             !.pins = [v \in Voters |-> {}]]

Replace ==
    /\ s.loss.status = "recorded" /\ ~s.replacement
    /\ s' = [s EXCEPT !.replacement = TRUE]

RecoverJoint ==
    /\ Mutation = "allow-joint-recovery" /\ s.phase = "joint" /\ ~s.recovered
    /\ s' = [s EXCEPT !.recovered = TRUE]

Next ==
    \/ Tick \/ StartRound \/ Sign \/ CloseSigning \/ Deliver
    \/ Elect \/ Final \/ ApplyFinal \/ AppendLoss \/ Overwrite
    \/ Commit \/ ApplyLoss \/ Replace \/ RecoverJoint
    \/ \E v \in Voters:
         ObserveLoss(v) \/ Snapshot(v) \/ StoreLoss(v) \/
         (\E kind \in {"exact","term","round","cut"}: Reply(v,kind))
    \/ \E v \in Old: Seal(v)
    \/ \E q \in SUBSET Voters: ConfirmCut(q) \/ Promise(q,"old") \/ Promise(q,"new")

Spec == Init /\ [][Next]_s

SignatureSafe == ~s.badSignature
OriginalDeadline == s.delivered # "none" => s.due = GrantDue
ExactFinal == s.finalTerm > 0 => MajorityOf(s.finalSeals, Old) /\ s.cutTerm = s.finalTerm
SealRetention == SealsAt(Cut) \subseteq s.sealed
SealDrained == \A v \in s.sealed: ~Held(v) \/ s.carryView = "new"
CutoffRetention == s.now >= GrantApplied => \A v \in Voters: s.cutoff[v] = GrantApplied
PinsExact == \A v \in Voters: s.pins[v] = {p \in s.admitted[v]: p[2] > s.resolvedThrough}
PinnedPromiseSafe == ~s.badPromise
TimedAdmission == s.loss.status \notin {"none","overwritten","conflict"} => s.timed
ExactLoss == s.loss.status \in {"committed","recorded"} =>
    Quorum(s.loss.copies, s.loss.view) /\ s.loss.committedAs = s.loss.origin
NoJointRecovery == ~s.recovered
Guarantee ==
    (Quorum(s.loss.copies, s.loss.view) \/ s.loss.status \in {"committed","recorded"} \/ s.replacement)
    => ~Live

NoJointRenewal == s.delivered # "joint"
NoDelayedAcrossCut == s.delivered # "new"
NoResumedFinal == ~(s.resumed /\ s.phase = "new" /\ s.snapshotSeal)
NoLiveFinal == ~(s.earlyFinal /\ s.signed /\ s.phase = "new" /\ s.now < GrantDue)
NoHistoricalSnapshot == ~(s.snapshotPin /\ s.loss.status = "overwritten")
NoConflictResolution == ~(s.snapshotPin /\ s.phase = "new" /\ s.resolvedThrough = LossIndex("joint"))
NoInheritedLoss == ~(s.replacement /\ s.loss.origin < s.term /\ s.now < s.installed+Wait)
NoFreshSuccessorLoss == ~(s.replacement /\ s.term = 2 /\ s.loss.origin = s.term)
NoPostFinalLoss == ~(s.replacement /\ s.loss.view = "new")
NoOldOnlyWhileJoint == ~(s.loss.status = "pending" /\ s.loss.view = "joint" /\
                         MajorityOf(s.loss.copies, Old) /\ ~MajorityOf(s.loss.copies, New))
NoNewOnlyWhileJoint == ~(s.loss.status = "pending" /\ s.loss.view = "joint" /\
                         MajorityOf(s.loss.copies, New) /\ ~MajorityOf(s.loss.copies, Old))
=============================================================================
