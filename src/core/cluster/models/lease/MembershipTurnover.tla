------------------------- MODULE MembershipTurnover -------------------------
EXTENDS LeaseClock, LossPins
CONSTANT Mutation
VARIABLE s
Old == {1,2,3}
New == {2,4}
Voters == Old \cup New
Removed == Old \ New
Leader == 2
Epoch == 1
D == 6
P == 7
StopTailTicks == 1
Challenge == 4

(* One host-only execution. Its term-1 grant was committed and signed by
   voter 1 for the request sent at tick zero. Learner 4 has caught up.
   The joint entry, unlike the grant, has no new-list majority yet. *)
Grant == <<[kind |-> "grant", term |-> 1, send |-> 0]>>
Joint == Append(Grant,[kind |-> "joint", term |-> 1, old |-> Old, new |-> New])
Barrier == Append(Joint,[kind |-> "barrier", term |-> 2])
Final == Append(Barrier,[kind |-> "final", term |-> 2, members |-> New])
LossEntry == [kind |-> "loss", term |-> 2]
Loss == Append(Final,LossEntry)
JointLoss == Append(Barrier,LossEntry)
Stored(prefix) == {v \in Voters: Prefix(prefix,s.log[v])}
Cut(epoch) == [epoch |-> epoch, leader |-> Leader, prefix |-> Barrier]
Seal(v,epoch) == [voter |-> v, cut |-> Cut(epoch)]
Exact == {v \in Old: Seal(v,Epoch) \in s.mail}
Stale == [Seal(1,Epoch) EXCEPT !.cut.prefix[2].new = {2,3}]
Evidence ==
    CASE Mutation = "wrong-cut" -> {r.voter: r \in {m \in s.mail: m.cut.epoch = Epoch}}
      [] Mutation = "wrong-epoch" -> {r.voter: r \in {m \in s.mail: m.cut.prefix = Barrier}}
      [] OTHER -> Exact
JointQuorum(vs) == CommitQuorum(vs,Old,New,TRUE)

(* Host time is real time. Each old voter has a fixed rate and advances
   an extra tick at t=5. The correction is charged in both waits. *)
Clock(v,t) == s.rate[v]*t + (IF t >= 5 THEN 1 ELSE 0)
Age(v,at) == Clock(v,s.t) - Clock(v,at)
Wait(d) == DrainBound(d,StopTailTicks,0,1,2,1)
Held(v) == v \in s.replies /\
    Age(v,Challenge) < (IF Mutation = "short-reserve" THEN Wait(P-StopTailTicks) ELSE Wait(P))
Ready ==
    /\ Mutation \in {"no-wait","skip-install"} \/ Age(Leader,s.install) >= Wait(D)
    /\ Mutation \in {"no-wait","skip-cutoff"} \/ Age(Leader,s.cutoff) >= Wait(D)
Live == s.t < s.due + StopTailTicks
DurableLoss == MajorityOf(Stored(Loss),New) \/ JointQuorum(Stored(JointLoss))

Init ==
    /\ s \in { [phase |-> "inherit", t |-> 0, rate |-> rates,
                 log |-> [v \in Voters |-> IF v \in {1,2} THEN Joint ELSE Grant],
                 install |-> 0, cutoff |-> 0, proof |-> {},
                 sealed |-> {}, mail |-> {Seal(1,Epoch-1),Stale}, reboot |-> 0,
                 replies |-> {}, delivered |-> 0, due |-> D,
                 activated |-> 0, refused |-> FALSE, blocked |-> FALSE,
                 deferred |-> FALSE, committed |-> FALSE, recorded |-> FALSE]:
                    rates \in [Old -> 1..2] }

(* A scheduled election. The successor has the newest prefix and wins a
   ballot from both lists. Voters without the joint entry receive it
   together with the current-term barrier in the next replication round. *)
Elect ==
    /\ s.phase = "inherit"
    /\ JointQuorum({2,3,4})
    /\ \A v \in {2,3,4}: Prefix(s.log[v],s.log[Leader])
    /\ s' = [s EXCEPT !.phase = "replicate", !.t = 1, !.install = 1,
                      !.log[Leader] = Barrier]

Replicate(v) ==
    /\ s.phase = "replicate" /\ v \notin Stored(Barrier)
    /\ s' = [s EXCEPT !.log[v] = Barrier]

(* Freeze the actual durable matches used for the inherited joint entry.
   Catch-up after this point cannot retroactively repair a bad quorum.
   The successor applies the grant either before election or with the
   barrier. Its local sample, not the original signer's, governs loss. *)
CommitBarrier ==
    LET matches == Stored(Barrier) IN
    /\ s.phase = "replicate"
    /\ CASE Mutation = "old-only" -> MajorityOf(matches,Old)
         [] Mutation = "new-only" -> MajorityOf(matches,New)
         [] OTHER -> JointQuorum(matches)
    /\ \E applied \in {0,2}:
        s' = [s EXCEPT !.proof = matches, !.phase = "joint",
                       !.cutoff = applied, !.t = 2]

(* The two removed voters lack fresh majority evidence. The stale host
   sends one old-list challenge. Each signer persists its reservation
   before its reply can be delivered. The other replicas catch up. *)
ChallengeOld ==
    /\ s.phase = "joint"
    /\ s' = [s EXCEPT !.phase = "sealing", !.t = Challenge,
                      !.log = [v \in Voters |-> Barrier]]

Promise(v) ==
    /\ s.t = Challenge /\ s.delivered = 0 /\ v \in Removed \ s.replies
    /\ Mutation = "promise-after-seal" \/ v \notin s.sealed
    /\ s' = [s EXCEPT !.replies = @ \cup {v}]

Deliver ==
    /\ s.phase \in {"sealing","final","active"} /\ s.delivered = 0
    /\ s.t < s.due /\ s.replies # {}
    /\ s' = [s EXCEPT !.delivered = s.t,
        !.due = IF 2*Cardinality(s.replies) >= Cardinality(Old)
                THEN Challenge+P ELSE @]

SealOld(v) ==
    /\ s.phase = "sealing" /\ v \in Old \ s.sealed
    /\ s.log[v] = Barrier /\ (Mutation = "early-seal" \/ ~Held(v))
    /\ s' = [s EXCEPT !.sealed = @ \cup {v}, !.mail = @ \cup {Seal(v,Epoch)}]

(* A sent attestation remains in flight while its issuer restarts. *)
Restart(v) ==
    /\ s.phase = "sealing" /\ s.reboot = 0 /\ v \in s.sealed
    /\ s' = [s EXCEPT !.reboot = v,
        !.sealed = IF Mutation = "forget-seal" THEN @ \ {v} ELSE @]

CanActivate == Mutation = "no-seal" \/ MajorityOf(Evidence,Old)
Activate ==
    /\ s.phase = "sealing" /\ CanActivate
    /\ s' = [s EXCEPT !.phase = "final", !.activated = s.t, !.log[Leader] = Final]
ApplyFinal ==
    /\ s.phase = "final"
    /\ s' = [s EXCEPT !.phase = "active", !.log[4] = Final]

(* Try fresh loss every tick once final is applied. Measure safety on
   the second durable copy, independently of notification and apply. *)
WaitOrRefuse ==
    /\ s.phase = "sealing" \/ (s.phase = "active" /\ ~Ready)
    /\ s.t < 20
    /\ s' = [s EXCEPT !.t = @+1,
        !.blocked = @ \/ (s.phase = "sealing" /\ ~CanActivate /\ s.due > D /\
                          s.sealed = {Leader} /\ Ready /\ Live),
        !.refused = @ \/ (s.phase = "active" /\ s.t < D)]
AppendLoss ==
    /\ s.phase = "active" /\ Ready
    /\ s' = [s EXCEPT !.phase = "loss", !.log[Leader] = Loss]
Confirm ==
    /\ s.phase = "loss" /\ s.log[4] = Final
    /\ s' = [s EXCEPT !.log[4] = Loss]

(* Alternative suffix. Stay joint instead of proposing final membership.
   The leader and learner-turned-voter can supply all new-list matches,
   but the two removed voters can each defer the same entry. *)
StayJoint ==
    /\ s.phase = "sealing" /\ s.sealed = {} /\ s.t = Challenge+1
    /\ s.delivered > 0
    /\ s' = [s EXCEPT !.phase = "waiting"]
JointAppend ==
    /\ s.phase = "waiting" /\ Ready
    /\ s' = [s EXCEPT !.phase = "joint-loss", !.log[Leader] = JointLoss]
JointStore(v) ==
    /\ s.phase = "joint-loss" /\ s.log[v] = Barrier
    /\ Mutation = "ignore-reserve" \/ ~Held(v)
    /\ s' = [s EXCEPT !.log[v] = JointLoss]
JointWait ==
    /\ (s.phase = "waiting" /\ ~Ready) \/
       (s.phase = "joint-loss" /\ Stored(JointLoss) = New /\ \A v \in Removed: Held(v))
    /\ s.t < 20
    /\ s' = [s EXCEPT !.t = @+1, !.deferred = @ \/ (s.phase = "joint-loss" /\ Live)]
Commit ==
    /\ DurableLoss \/ (Mutation = "new-only-loss" /\ MajorityOf(Stored(JointLoss),New))
    /\ ~s.committed
    /\ s' = [s EXCEPT !.committed = TRUE]
Apply ==
    /\ s.committed /\ ~s.recorded
    /\ s' = [s EXCEPT !.recorded = TRUE]

Next == Elect \/ CommitBarrier \/ ChallengeOld \/ Deliver \/ Activate \/ ApplyFinal
        \/ WaitOrRefuse \/ AppendLoss \/ Confirm \/ Commit \/ Apply
        \/ StayJoint \/ JointAppend \/ JointWait
        \/ (\E v \in Voters: Replicate(v) \/ SealOld(v) \/ Restart(v) \/ Promise(v) \/ JointStore(v))
        \/ (s.recorded /\ UNCHANGED s)
Spec == Init /\ [][Next]_s

Guarantee == (DurableLoss \/ s.committed \/ s.recorded) => ~Live
JointEvidence == s.proof # {} => JointQuorum(s.proof)
JointStorage == \A v \in Stored(JointLoss): ~Held(v)
SealDrain == \A v \in s.sealed: ~Held(v)
SealPersistence == Exact \subseteq s.sealed
FinalEvidence == s.activated > 0 => MajorityOf(Exact,Old)
LocalWait == Stored(Loss) \cup Stored(JointLoss) # {} =>
    /\ Age(Leader,s.install) >= Wait(D)
    /\ Age(Leader,s.cutoff) >= Wait(D)

(* Negative invariants. Require a completed loss record in every witness. *)
NoLiveChange == ~(s.recorded /\ s.refused /\ s.install < s.activated /\ s.activated < D)
NoDelayedReply == ~(s.recorded /\ s.reboot \in Removed \ s.replies /\ s.activated > 0 /\
                     s.activated < s.delivered /\
                     Cardinality(s.replies) = 1 /\ s.due = D)
NoBlockedCarry == ~(s.recorded /\ s.blocked /\ s.due = Challenge+P /\
                     s.activated >= s.due+StopTailTicks)
NoJointDeferral == ~(s.recorded /\ s.deferred /\ s.due = Challenge+P /\ s.activated = 0)
=============================================================================
