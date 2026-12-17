----------------------------- MODULE JointLease -----------------------------
EXTENDS LossPins
CONSTANT Mutation, Mode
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
   The joint grant for send 1 can be written after receipt at 2.
   The previously accepted host deadline is 7. *)
Send == 1
Received == 2
GrantAppend == 3
Duration == 10
Freshness == 5
StopTail == 1
Wait == Duration + StopTail
Carry == 10
GrantDue == Send + Duration
Horizon == 26
NoRound == [start |-> 0, term |-> 0, replies |-> [v \in Voters |-> "none"], lost |-> {}]
NoCertificate == [start |-> 0, signedAt |-> 0, issuer |-> 0, issuerTerm |-> 0, voters |-> {}]
NoLoss == [status |-> "none", origin |-> 0, view |-> "none",
           copies |-> {}, committedAs |-> 0]
NoPromise == [voters |-> {}, view |-> "none"]
ExactSeal(v) == <<v, Cut>>
StaleSeal(v) == <<v, OtherCut>>
OtherEpochSeal(v) == <<v, <<Epoch+1, JointIndex, Old, New>>>>
SealsAt(cut) == {v \in Old: <<v,cut>> \in s.attested}
SlotPin(origin, view) == <<Epoch, LossIndex(view), origin, view, Cut>>
Pin == SlotPin(s.loss.origin, s.loss.view)
LeaseLeader == s.leader \in (IF s.phase = "joint" THEN Old \cap New ELSE New)
SigningSearch == Mode = "signing"
RelaxSigning == Mutation = "relax-signing"

Init ==
    \E issuer \in (IF SigningSearch THEN Voters ELSE {2}):
    s = [now |-> IF SigningSearch THEN 1 ELSE GrantAppend,
         term |-> 1, leader |-> issuer, installed |-> 0,
         cutoff |-> [v \in Voters |-> 0], appliedGrant |-> [v \in Voters |-> 0],
         grantCopies |-> {}, grantCommitted |-> FALSE, phase |-> "joint",
         signing |-> TRUE, round |-> NoRound, signed |-> FALSE,
         certificate |-> NoCertificate, delivered |-> "none", due |-> 7,
         carryDue |-> 0, carryView |-> "none", carryRounds |-> 0, pendingPromise |-> NoPromise,
         reserved |-> [v \in Voters |-> 0], sealed |-> {},
         attested |-> {StaleSeal(1), OtherEpochSeal(1)}, cutTerm |-> 0,
         finalSeals |-> {}, finalTerm |-> 0, earlyFinal |-> FALSE, resumed |-> FALSE,
         loss |-> NoLoss, timed |-> TRUE, fault |-> "none",
         pins |-> [v \in Voters |-> {}], admitted |-> [v \in Voters |-> {}],
         resolvedThrough |-> GrantIndex, snapshotSeal |-> FALSE, snapshotPin |-> FALSE,
         replacement |-> FALSE, recovered |-> FALSE, restartedHold |-> FALSE]

(* Once drained, the exact grant sample has no remaining timing effect.
   Keep its application distinguishable from a missing sample. *)
DrainedSample(sample) ==
    IF sample > 0 /\ s.now+1 >= sample+Wait THEN -1 ELSE sample

Tick ==
    /\ s.now < Horizon /\ s.loss.status \notin {"committed","recorded"}
    /\ s' = [s EXCEPT !.now = @+1, !.pendingPromise = NoPromise,
             !.signing = @ /\ s.now+1 < GrantDue,
             !.round = IF s.now+1 >= GrantDue THEN NoRound ELSE @,
             !.reserved = [v \in Voters |-> IF @[v] <= s.now+1 THEN 0 ELSE @[v]],
             !.cutoff = [v \in Voters |-> DrainedSample(@[v])],
             !.appliedGrant = [v \in Voters |-> DrainedSample(@[v])]]

(* Acknowledged storage for one exact grant entry. The signing search
   varies local storage and application independently. The larger
   turnover search uses a completed exchange over either of two joint
   quorums, then tracks which voters have actually applied. *)
StoreGrant(q) ==
    /\ s.signing /\ s.now = GrantAppend
    /\ ~s.grantCommitted /\ s.term = 1
    /\ IF SigningSearch
       THEN Cardinality(q) = 1 /\ q \cap s.grantCopies = {} /\
            (s.grantCopies = {} => q = {s.leader})
       ELSE s.now = GrantAppend /\ s.grantCopies = {} /\ q \in {{2,3},{1,2,4}}
    /\ s' = [s EXCEPT !.grantCopies = @ \cup q]

CommitGrant ==
    /\ s.signing /\ ~s.grantCommitted /\ Joint(s.grantCopies)
    /\ s.leader \in s.grantCopies
    /\ s.now \in {GrantAppend,4}
    /\ s' = [s EXCEPT !.grantCommitted = TRUE,
             !.appliedGrant = IF SigningSearch THEN @
                             ELSE [v \in Voters |-> IF v \in s.grantCopies THEN s.now ELSE 0],
             !.cutoff = IF SigningSearch THEN @
                        ELSE [v \in Voters |-> IF v \in s.grantCopies THEN s.now ELSE 0]]

ApplyGrant(v) ==
    /\ SigningSearch /\ s.grantCommitted /\ s.appliedGrant[v] = 0
    /\ v \in s.grantCopies \/ (v = s.leader /\ s.term > 1)
    /\ v = s.leader /\ s.now \in {GrantAppend,4}
    /\ s' = [s EXCEPT !.appliedGrant[v] = s.now, !.cutoff[v] = s.now]

(* One ReadIndex round. Delivery order and loss observations interleave
   with the leader clock. An authenticated reply can be stale by term,
   round identity, or exact configuration. Old counters are represented
   by the set of voters with an observation since the round started. *)
StartRound ==
    /\ s.signing /\ s.round = NoRound /\ s.now < GrantDue
    /\ IF SigningSearch THEN s.now \in {Received,GrantAppend,4} ELSE s.now = GrantAppend
    /\ s' = [s EXCEPT !.round.start = s.now, !.round.term = s.term,
                         !.round.replies[s.leader] = "exact"]

Reply(v, kind) ==
    /\ s.signing /\ s.round.start > 0 /\ s.now < GrantDue
    /\ v # s.leader /\ s.round.replies[v] = "none"
    /\ IF SigningSearch THEN s.now <= s.round.start+1
       ELSE kind = "exact" /\ s.now = GrantAppend /\ v \in s.grantCopies
    /\ s' = [s EXCEPT !.round.replies[v] = kind]

ReplyKinds ==
    CASE ~SigningSearch -> {"exact"}
      [] Mutation = "wrong-term-ack" -> {"exact","term"}
      [] Mutation = "other-round-ack" -> {"exact","round"}
      [] Mutation = "other-cut-ack" -> {"exact","cut"}
      [] OTHER -> {"exact","ineligible"}

ObserveLoss(v) ==
    /\ SigningSearch /\ s.signing /\ v # s.leader /\ s.round.start > 0
    /\ s.round.lost = {} /\ s.now < GrantDue
    /\ s' = [s EXCEPT !.round.lost = @ \cup {v}]

Responders ==
    {v \in Voters:
        /\ s.round.replies[v] \in CASE Mutation = "wrong-term-ack" -> {"exact","term"}
                                      [] Mutation = "other-round-ack" -> {"exact","round"}
                                      [] Mutation = "other-cut-ack" -> {"exact","cut"}
                                      [] OTHER -> {"exact"}
        /\ v \notin s.round.lost \/ Mutation = "ignore-observed-loss"}

Sign ==
    /\ s.signing /\ s.phase = "joint" /\ s.leader \in Voters /\ s.now < GrantDue
    /\ (s.grantCommitted /\ s.appliedGrant[s.leader] > 0) \/ Mutation = "contact-as-grant-proof"
    /\ SigningSearch \/ s.now = GrantAppend
    /\ s.term = 1 \/ Mutation = "sign-inherited" \/ RelaxSigning
    /\ s.round.start > 0 /\ s.round.term = s.term
    /\ s.round.start > Received \/ Mutation = "early-round" \/ RelaxSigning
    /\ s.now - s.round.start <= Freshness \/ Mutation = "aged-round" \/ RelaxSigning
    /\ CASE Mutation = "old-only-sign" -> MajorityOf(Responders, Old)
         [] Mutation = "new-only-sign" -> MajorityOf(Responders, New)
         [] RelaxSigning -> MajorityOf(Responders, Old) \/ MajorityOf(Responders, New)
         [] OTHER -> Joint(Responders)
    /\ s' = [s EXCEPT !.signing = FALSE, !.round = NoRound, !.signed = TRUE,
          !.certificate = IF SigningSearch /\ ~RelaxSigning
                          THEN [start |-> s.round.start, signedAt |-> s.now, issuer |-> s.leader, issuerTerm |-> s.term,
                                voters |-> {v \in Voters \ s.round.lost: s.round.replies[v] = "exact"}]
                          ELSE NoCertificate]

CloseSigning ==
    /\ s.signing /\ s.now >= GrantAppend
    /\ s' = [s EXCEPT !.signing = FALSE, !.round = NoRound,
             !.grantCopies = IF s.grantCommitted THEN @ ELSE {}]

MaxDue == IF s.carryDue > s.due THEN s.carryDue ELSE s.due

Deliver ==
    /\ s.signed /\ s.delivered = "none" /\ s.now < GrantDue /\ s.now < MaxDue
    /\ s' = [s EXCEPT !.delivered = s.phase,
          !.due = IF Mutation = "receipt-deadline" THEN s.now+Duration ELSE GrantDue]

(* Include every signed grant that the host could have received, even
   when a particular interleaving leaves the reply undelivered. *)
Live == s.now < MaxDue + StopTail \/ (s.signed /\ s.now < GrantDue + StopTail)
Held(v) == s.now < s.reserved[v]
Blocking(q, voters) == q \subseteq voters /\ Cardinality(q) = 2

PromiseEligible(q, view) ==
    /\ ~s.signing /\ s.now < MaxDue /\ s.now+Carry > s.carryDue
    /\ (s.carryRounds = 0 /\ s.now \in {4,9}) \/
       (s.carryRounds = 1 /\ s.now = 15 /\ view = s.carryView /\
        s.loss.status \in {"pending","overwritten"})
    /\ s.loss.status \notin {"committed","recorded"}
    /\ Blocking(q, IF view = "old" THEN Old ELSE New)
    /\ \A v \in q:
          /\ s.pins[v] = {} \/ Mutation = "ignore-pin"
          /\ view = "new" \/ v \notin s.sealed \/ Mutation = "promise-after-seal"

StagePromise(q, view) ==
    /\ s.pendingPromise = NoPromise /\ PromiseEligible(q, view)
    /\ s' = [s EXCEPT !.pendingPromise = [voters |-> q, view |-> view]]

Promise ==
    LET q == s.pendingPromise.voters
        view == s.pendingPromise.view
    IN /\ s.pendingPromise # NoPromise /\ PromiseEligible(q, view)
       /\ s' = [s EXCEPT !.carryDue = s.now+Carry, !.carryView = view, !.carryRounds = @+1,
                         !.pendingPromise = NoPromise,
                         !.reserved = [v \in Voters |-> IF v \in q THEN s.now+Carry+StopTail ELSE @[v]]]

(* The confirmed joint prefix is a Raft input. A successor needs new
   term-local evidence of that same immutable cut. The old issuance
   refusals survive abandonment; returning to old-only is disallowed. *)
ConfirmCut(q) ==
    /\ ~s.signing /\ s.phase = "joint" /\ s.cutTerm # s.term /\ Joint(q)
    /\ ~SigningSearch \/ s.now = 4
    /\ s' = [s EXCEPT !.cutTerm = s.term]

Seal(v) ==
    /\ s.phase = "joint" /\ s.cutTerm = s.term /\ v \notin s.sealed
    /\ ~SigningSearch \/ (v \in {1,2} /\ s.now = 4)
    /\ Mutation = "seal-before-drain" \/ ~Held(v) \/ s.carryView = "new"
    /\ s' = [s EXCEPT !.sealed = @ \cup {v}, !.attested = @ \cup {ExactSeal(v)}]

ElectionVoters == IF s.phase = "joint" THEN Voters ELSE New
Elect(v) ==
    /\ s.now \in {4,15} /\ s.phase # "final"
    /\ s.term = 1 \/ (s.term = 2 /\ s.phase = "new" /\ s.leader \notin New)
    /\ v \in ElectionVoters /\ v # s.leader
    /\ SigningSearch \/ ~s.signing
    /\ ~SigningSearch \/ (v = 3 /\ s.now = 4)
    /\ s.loss.status \notin {"recorded","conflict"}
    /\ Quorum(s.loss.copies, s.loss.view) => v \in s.loss.copies
    /\ s' = [s EXCEPT !.term = @+1, !.leader = v, !.installed = s.now, !.round = NoRound,
             !.appliedGrant[v] = IF ~SigningSearch /\ s.grantCommitted /\ @ = 0 THEN s.now ELSE @,
             !.cutoff[v] = IF ~SigningSearch /\ s.grantCommitted /\ @ = 0 THEN s.now ELSE @,
             !.resumed = Cardinality(s.sealed) = 1 /\ s.phase = "joint",
             !.sealed = IF Mutation = "unseal-on-abandon" THEN {} ELSE @]

SealProof ==
    CASE Mutation = "wrong-cut-seal" -> SealsAt(Cut) \cup SealsAt(OtherCut)
      [] Mutation = "wrong-epoch-seal" -> SealsAt(Cut) \cup SealsAt(<<Epoch+1, JointIndex, Old, New>>)
      [] OTHER -> SealsAt(Cut)

Final ==
    /\ s.phase = "joint"
    /\ ~SigningSearch \/ s.now = 4
    /\ s.cutTerm = s.term \/ (Mutation = "reuse-cut-proof" /\ s.cutTerm > 0)
    /\ s.loss.status \in {"none","overwritten"}
    /\ Mutation = "no-seal" \/ MajorityOf(SealProof, Old)
    /\ s' = [s EXCEPT !.phase = "final", !.finalTerm = s.term, !.earlyFinal = s.now < GrantDue,
             !.finalSeals = SealsAt(Cut),
             !.loss.status = IF @ = "overwritten" THEN "conflict" ELSE @]

ApplyFinal ==
    /\ s.phase = "final"
    /\ ~SigningSearch \/ s.now = 4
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
    /\ LeaseLeader /\ Ready /\ ~Held(s.leader)
    /\ s.grantCommitted => s.appliedGrant[s.leader] # 0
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

Snapshot(v, through) ==
    LET sample == IF through = GrantIndex /\ s.appliedGrant[v] = 0
                  THEN s.now ELSE s.appliedGrant[v]
    IN /\ s.fault = "none" /\ ~s.signing /\ s.phase = "joint"
       /\ s.now \in {4,15}
       /\ s.loss.status \notin {"committed","recorded"}
       /\ v \in s.sealed \/ s.pins[v] # {}
       /\ through < LossIndex("joint")
       /\ IF through = JointIndex THEN s.appliedGrant[v] = 0 ELSE s.grantCommitted
       /\ s' = [s EXCEPT !.fault = IF through = JointIndex THEN "older-snapshot" ELSE "snapshot",
                !.snapshotSeal = v \in s.sealed,
                !.snapshotPin = s.loss.status = "overwritten" /\ s.pins[v] # {},
                !.sealed = IF Mutation = "drop-snapshot-seal" THEN @ \ {v} ELSE @,
                !.pins[v] = IF Mutation = "drop-snapshot-pin" THEN {} ELSE @,
                !.appliedGrant[v] = sample,
                !.cutoff[v] = IF Mutation = "drop-snapshot-cutoff" THEN 0 ELSE sample]

(* A staged round has no durable force. An active reservation does.
   Across a new clock origin, start its full conservative hold again. *)
Restart(v, newOrigin) ==
    /\ s.fault = "none" /\ s.now \in {4,9,15}
    /\ Held(v) \/ v \in s.pendingPromise.voters \/ (v = s.leader /\ s.round # NoRound)
    /\ s' = [s EXCEPT !.fault = "restart",
             !.round = IF v = s.leader THEN NoRound ELSE @,
             !.pendingPromise = IF v \in @.voters THEN NoPromise ELSE @,
             !.reserved[v] = CASE Mutation = "restart-drops-hold" -> 0
                               [] newOrigin /\ Held(v) -> s.now+Carry+StopTail
                               [] OTHER -> @,
             !.restartedHold = newOrigin /\ Held(v) /\ s.reserved[v] < s.now+Carry+StopTail]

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
    \/ Tick \/ StartRound \/ Sign \/ CloseSigning \/ Deliver \/ CommitGrant
    \/ AppendLoss \/ Commit \/ ApplyLoss \/ Replace
    \/ Final \/ ApplyFinal
    \/ ~SigningSearch /\ (Overwrite \/ Promise \/ RecoverJoint)
    \/ \E v \in Voters:
         ObserveLoss(v) \/ Elect(v) \/ StoreLoss(v) \/ ApplyGrant(v) \/
         (~SigningSearch /\ (\E through \in {JointIndex, GrantIndex}: Snapshot(v,through))) \/
         (\E newOrigin \in BOOLEAN: Restart(v,newOrigin)) \/
         (\E kind \in ReplyKinds: Reply(v,kind))
    \/ \E v \in Old: Seal(v)
    \/ \E q \in SUBSET Voters:
         StoreGrant(q) \/ ConfirmCut(q) \/
         (~SigningSearch /\ (StagePromise(q,"old") \/ StagePromise(q,"new")))

Spec == Init /\ [][Next]_s

(* Signing authorization is observed on the emitted round certificate.
   It is checked independently of the physical replacement invariant. *)
SignatureSafe ==
    SigningSearch /\ s.signed =>
       LET issued == s.certificate IN
       /\ issued.issuerTerm = 1
       /\ issued.issuer \in Voters
       /\ Received < issued.start
       /\ issued.signedAt <= issued.start + Freshness
       /\ Joint(issued.voters)
OriginalDeadline == s.delivered # "none" => s.due = GrantDue
ExactFinal == s.finalTerm > 0 => MajorityOf(s.finalSeals, Old) /\ s.cutTerm = s.finalTerm
SealRetention == SealsAt(Cut) \subseteq s.sealed
SealDrained == \A v \in s.sealed: ~Held(v) \/ s.carryView = "new"
CutoffRetention == s.cutoff = s.appliedGrant
PinsExact == \A v \in Voters: s.pins[v] = {p \in s.admitted[v]: p[2] > s.resolvedThrough}
TimedAdmission == s.loss.status \notin {"none","overwritten","conflict"} => s.timed
ExactLoss == s.loss.status \in {"committed","recorded"} =>
    Quorum(s.loss.copies, s.loss.view) /\ s.loss.committedAs = s.loss.origin
NoJointRecovery == ~s.recovered
Guarantee ==
    (Quorum(s.loss.copies, s.loss.view) \/ s.loss.status \in {"committed","recorded"} \/ s.replacement)
    => ~Live

NoJointRenewal == s.delivered # "joint"
NoOldOnlyIssuer == s.certificate.issuer \notin Old \ New
NoNewOnlyIssuer == s.certificate.issuer \notin New \ Old
NoDelayedAcrossCut == s.delivered # "new"
NoResumedFinal == ~(s.resumed /\ s.phase = "new" /\ s.snapshotSeal /\ s.fault = "older-snapshot")
NoRemovedLeader == ~(s.phase = "new" /\ s.term = 3)
NoRestartHold == ~s.restartedHold
NoLiveFinal == ~(s.earlyFinal /\ s.signed /\ s.phase = "new" /\ s.now < GrantDue)
NoHistoricalSnapshot == ~(s.snapshotPin /\ s.fault = "older-snapshot" /\ s.loss.status = "overwritten")
NoConflictResolution == ~(s.snapshotPin /\ s.phase = "new" /\ s.resolvedThrough = LossIndex("joint"))
NoInheritedLoss == ~(s.replacement /\ s.loss.origin < s.term /\ s.now < s.installed+Wait)
NoFreshSuccessorLoss == ~(s.replacement /\ s.term = 2 /\ s.loss.origin = s.term)
NoPostFinalLoss == ~(s.replacement /\ s.loss.view = "new")
NoOldOnlyWhileJoint == ~(s.loss.status = "pending" /\ s.loss.view = "joint" /\
                         MajorityOf(s.loss.copies, Old) /\ ~MajorityOf(s.loss.copies, New))
NoNewOnlyWhileJoint == ~(s.loss.status = "pending" /\ s.loss.view = "joint" /\
                         MajorityOf(s.loss.copies, New) /\ ~MajorityOf(s.loss.copies, Old))

(* D114 isolates scope identity from the timing and storage schedules above.
   The four committed activations use Old, New, Old, New. Each handoff
   preserves the incoming scope when it applies the final configuration.
   Evidence of the exact joint cut and other loss waits are inputs here. *)
ActivationVoters(a) == IF a % 2 = 1 THEN Old ELSE New
UnscopedHold == [scope |-> 0, voters |-> {1,2}, through |-> 2]

ActivationInit ==
    s = [now |-> 0, active |-> 1, joint |-> FALSE, seals |-> {},
         holds |-> {UnscopedHold}, issued |-> FALSE, replaced |-> FALSE]

ActivationTick ==
    /\ s.now < 5 /\ ~s.replaced
    /\ s' = [s EXCEPT !.now = @+1, !.holds = {h \in @: h.through > s.now+1}]

BeginActivation ==
    /\ ~s.joint /\ s.active < 4 /\ ~s.replaced
    /\ s' = [s EXCEPT !.joint = TRUE]

ScopeHolds(v, a) ==
    \E h \in s.holds:
        v \in h.voters /\ (h.scope = a \/ (h.scope = 0 /\ Mutation # "ignore-unscoped-hold"))

SealActivation(v) ==
    /\ s.joint /\ v \in ActivationVoters(s.active) /\ <<s.active,v>> \notin s.seals
    /\ ~ScopeHolds(v, s.active)
    /\ s' = [s EXCEPT !.seals = @ \cup {<<s.active,v>>}]

SealedVoters(a) ==
    {v \in ActivationVoters(a):
        \E seal \in s.seals:
            seal[2] = v /\ (seal[1] = a \/
                (Mutation = "list-only-seal" /\ ActivationVoters(seal[1]) = ActivationVoters(a)))}

FinalizeActivation ==
    /\ s.joint /\ MajorityOf(SealedVoters(s.active), ActivationVoters(s.active))
    /\ s' = [s EXCEPT !.joint = FALSE, !.active = @+1]

(* A repeated list may issue again without erasing any of the first list's
   seals. Two voters can keep the target live, including its stop tail. *)
PromiseRecreated(q) ==
    /\ s.active = 3 /\ ~s.joint /\ ~s.issued /\ ~s.replaced
    /\ s.now \in {2,3} /\ Blocking(q, Old)
    /\ \A v \in q: <<s.active,v>> \notin s.seals
    /\ s' = [s EXCEPT !.issued = TRUE,
             !.holds = @ \cup {[scope |-> s.active, voters |-> q, through |-> s.now+2]}]

ReplaceAfterActivation(q) ==
    /\ s.active > 1 /\ ~s.joint /\ ~s.replaced
    /\ q \subseteq ActivationVoters(s.active) /\ MajorityOf(q, ActivationVoters(s.active))
    /\ \A h \in s.holds: h.voters \cap q = {}
    /\ s' = [s EXCEPT !.replaced = TRUE]

ActivationNext ==
    \/ ActivationTick \/ BeginActivation \/ FinalizeActivation
    \/ \E v \in Voters: SealActivation(v)
    \/ \E q \in SUBSET Voters: PromiseRecreated(q) \/ ReplaceAfterActivation(q)

ActivationSpec == ActivationInit /\ [][ActivationNext]_s
ActivationGuarantee == s.replaced => s.holds = {}
NoRecreatedPromise == ~s.issued
NoRecreatedCut == ~(s.active = 4 /\ s.issued /\ s.replaced)
=============================================================================
