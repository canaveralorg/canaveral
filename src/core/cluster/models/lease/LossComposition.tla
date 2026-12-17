--------------------------- MODULE LossComposition ---------------------------
EXTENDS LossPins, LeaseClock, TLC

CONSTANTS Voters, Horizon, Mutation, TrackWitnesses, PreexistingGrant, PromiseRounds
VARIABLE s

Symmetry == Permutations(Voters)
LeaseTicks == 2
StopTicks == 1
CarryTicks == 3
Wait == DrainBound(LeaseTicks, StopTicks, 0, 1, 1, 0)
MaxSlots == 5
Entry(kind, term, send) == [kind |-> kind, term |-> term, send |-> send]
Empty == Entry("empty", 0, -1)
NoSigner == [voter |-> 0, index |-> -1, term |-> 0, send |-> -1]
Max(a,b) == IF a >= b THEN a ELSE b

Init ==
    \E v \in Voters:
        s = [now |-> 0, term |-> 1, leader |-> v, installAge |-> 0,
             chosen |-> <<>>, suffix |-> [w \in Voters |-> Empty],
             matches |-> {}, applied |-> [w \in Voters |-> 0],
             cutoffAge |-> [w \in Voters |-> IF PreexistingGrant /\ w # v THEN Wait ELSE 0],
             pins |-> [w \in Voters |-> {}], admitted |-> [w \in Voters |-> {}],
             grants |-> 0, lastSigned |-> IF PreexistingGrant THEN -1 ELSE 0,
             signedTerm |-> 0, signedSend |-> IF PreexistingGrant THEN -1 ELSE 0,
             deposed |-> NoSigner, deposedSigned |-> FALSE, renewedAcrossElection |-> FALSE,
             carry |-> [rounds |-> 0, deadline |-> 0,
                        reserved |-> [w \in Voters |-> 0]],
             deferred |-> FALSE, refusedPromise |-> FALSE, chainedPromise |-> FALSE,
             fault |-> [kind |-> "none", leaderRestarted |-> FALSE,
                        currentPin |-> FALSE, historicalPin |-> FALSE],
             lossCommitTerm |-> 0, certified |-> TRUE, recorded |-> FALSE, replaced |-> FALSE]

Slot == Len(s.chosen) + 1
Pending == s.suffix[s.leader]
Previous == IF Slot = 1 THEN Empty ELSE s.chosen[Slot-1]
LossChosen == s.lossCommitTerm # 0
ActiveLeader == ~s.fault.leaderRestarted
Pin(e) == <<Slot, e.term>>
Stores(e) == {v \in Voters: s.suffix[v] = e}
Held(v) == s.now < s.carry.reserved[v]
OrdinaryDeadline == s.signedSend + LeaseTicks
CarryLive == s.carry.rounds > 0 /\ s.now < s.carry.deadline

(* A reply can be delayed or dropped. For this single execution, the latest
   signed send stamp dominates all earlier replies. Keep the entire possible
   execution envelope, including the stop tail, regardless of delivery. *)
OrdinaryLive == s.now < OrdinaryDeadline + StopTicks
CouldHoldLease == OrdinaryLive \/ (s.carry.rounds > 0 /\ s.now < s.carry.deadline + StopTicks)
WaitUsed == IF Mutation = "omit-tail" THEN Wait-StopTicks ELSE Wait
Drained ==
    /\ (Mutation = "skip-install" /\ s.term > 1) \/ s.installAge >= WaitUsed
    /\ (Mutation = "old-cutoff" \/ s.cutoffAge[s.leader] >= WaitUsed)

(* Once an anchor is drained, its exact age no longer affects admission. *)
Age(age) == IF age < WaitUsed THEN age+1 ELSE age
(* Once chosen, signing and promise creation are disabled. Advancing
   time could only shrink the execution envelope. Record and replacement
   therefore check the same envelope as at commitment. *)
Tick ==
    /\ s.now < Horizon /\ ~LossChosen
    /\ s' = [s EXCEPT !.now = @ + 1, !.installAge = Age(@),
                     !.cutoffAge = [v \in Voters |-> Age(@[v])],
                     !.carry.reserved = [v \in Voters |->
                         IF @[v] <= s.now+1 THEN 0 ELSE @[v]],
                     !.deposed = IF @.send + LeaseTicks <= s.now+1 THEN NoSigner ELSE @]

(* Index zero represents the optional preexisting, already applied grant
   at the first issuer. The successor has an older local cutoff sample,
   as in LossDrain's installation-bound case. Later grants use the log. *)
Issuer ==
    LET i == s.applied[s.leader]
        e == IF i > 0 THEN s.chosen[i]
             ELSE IF PreexistingGrant THEN Entry("grant", 1, 0) ELSE Empty
    IN IF ActiveLeader /\ i > s.lastSigned /\ e.kind = "grant" /\ e.term = s.term /\
          s.now < e.send + LeaseTicks
       THEN [voter |-> s.leader, index |-> i, term |-> e.term, send |-> e.send]
       ELSE NoSigner

(* The committed prefix is shared by construction. Elections choose a
   fresh-enough suffix using a voter majority. Match credit is term-local;
   the candidate may keep an inherited suffix or replace a competing one. *)
Elect(v) ==
    LET eligible == {w \in Voters: s.suffix[w].term <= s.suffix[v].term}
        isolated == MajorityOf(eligible \ {s.leader}, Voters)
    IN /\ s.term < 3 /\ ~LossChosen
       /\ v # s.leader \/ ~ActiveLeader
       /\ MajorityOf(eligible, Voters)
       /\ s' = [s EXCEPT !.leader = v, !.term = @ + 1, !.installAge = 0,
                        !.matches = IF s.suffix[v] = Empty THEN {} ELSE {v},
                        !.fault.leaderRestarted = FALSE,
                        !.deposed = IF isolated /\ Issuer # NoSigner THEN Issuer
                                    ELSE IF @.voter = v THEN NoSigner ELSE @]

(* A pin and the exact slot write become durable together. The append
   journal is a specification witness for retention, independent of the
   pins consulted by the protocol. A slot/term identifies an immutable
   confirmation for the one epoch and target. *)
Write(v, e) ==
    LET added == IF e.kind = "loss" THEN {Pin(e)} ELSE {}
        retained == IF Mutation = "drop-overwritten-pin" THEN
                        {p \in s.pins[v]: p[1] # Slot \/ p \in added}
                    ELSE s.pins[v]
    IN [s EXCEPT !.suffix[v] = e, !.pins[v] = retained \cup added,
                 !.admitted[v] = @ \cup added, !.matches = @ \cup {v},
                 !.deposed = IF @.voter = v THEN NoSigner ELSE @]


(* The grant and inert intent writes abstract a completed replication
   exchange. Commitment, local application and signing still interleave.
   Loss takes the per-voter write path instead. *)
WriteControl(e) ==
    LET written == Write(s.leader, e)
    IN [written EXCEPT !.suffix = [v \in Voters |-> e], !.matches = Voters,
                       !.deposed = NoSigner,
                       !.pins = IF Mutation = "drop-overwritten-pin" THEN
                                   [v \in Voters |-> {p \in written.pins[v]: p[1] # Slot}]
                                ELSE @]

CanAppend ==
    /\ ActiveLeader /\ ~LossChosen /\ Pending = Empty
    /\ Slot <= MaxSlots /\ s.applied[s.leader] = Slot-1

AppendGrant ==
    /\ CanAppend /\ s.grants < 2
    /\ s.now < OrdinaryDeadline
    /\ s' = [WriteControl(Entry("grant", s.term, s.now))
                 EXCEPT !.grants = @ + 1]

IntentReady == Previous.kind = "intent" /\ Previous.term = s.term

AppendIntent ==
    /\ CanAppend /\ Drained /\ Slot < MaxSlots
    /\ \A i \in DOMAIN s.chosen: s.chosen[i].kind # "intent" \/ s.chosen[i].term # s.term
    /\ s' = WriteControl(Entry("intent", s.term, -1))

AppendLoss ==
    /\ CanAppend /\ IntentReady /\ Drained
    /\ Mutation = "ignore-reservation" \/ ~Held(s.leader)
    /\ s' = Write(s.leader, Entry("loss", s.term, -1))

Store(v) ==
    /\ ActiveLeader /\ Pending # Empty /\ v \notin s.matches
    /\ IF Pending.kind # "loss"
       THEN s' = [s EXCEPT !.matches = Voters, !.deposed = NoSigner]
       ELSE IF s.suffix[v] # Pending
            THEN /\ s.applied[v] = Slot-1
                 /\ IF Held(v) /\ Mutation # "ignore-reservation"
                    THEN /\ TrackWitnesses /\ ~s.deferred
                         /\ s' = [s EXCEPT !.deferred = TRUE]
                    ELSE s' = Write(v, Pending)
            ELSE s' = Write(v, Pending)

(* Exact-prefix storage and receipt are atomic. For an inherited suffix,
   the current-term barrier is abstracted into this fresh match quorum.
   Resolving the slot discards competing suffixes but retires no pins. *)
Commit ==
    /\ ActiveLeader /\ Pending # Empty
    /\ MajorityOf(s.matches, Voters) \/
       (Mutation = "minority-commit" /\ Pending.kind = "loss")
    /\ s' = [s EXCEPT !.chosen = Append(@, Pending),
                     !.suffix = [v \in Voters |-> Empty], !.matches = {},
                     !.lossCommitTerm = IF Pending.kind = "loss" THEN s.term ELSE @,
                     !.certified = @ /\ MajorityOf(s.matches \cap Stores(Pending), Voters)]

ApplyThrough(v, index) ==
    LET crossed == (s.applied[v]+1)..index
    IN [s EXCEPT !.applied[v] = index,
                 !.cutoffAge[v] = IF \E i \in crossed: s.chosen[i].kind = "grant"
                                  THEN 0 ELSE @,
                 !.pins[v] = {p \in @: p[1] > index},
                 !.deposed = IF @.voter = v /\
                                (\E i \in crossed: s.chosen[i].term > @.term)
                             THEN NoSigner ELSE @,
                 !.recorded = @ \/ (\E i \in crossed: s.chosen[i].kind = "loss")]

Apply(v) ==
    /\ s.applied[v] < Len(s.chosen)
    /\ s' = ApplyThrough(v, Len(s.chosen))

(* Election alone does not revoke a cached, already committed and applied
   grant at the old issuer. Use its original stamp until it expires or the
   issuer learns the new term. Keep at most one such issuer. *)
Sign(issuer, old) ==
    /\ ~LossChosen /\ issuer.index > s.lastSigned
    /\ issuer # NoSigner /\ s.now < issuer.send + LeaseTicks
    /\ s' = [s EXCEPT !.lastSigned = issuer.index, !.signedSend = issuer.send,
                     !.signedTerm = IF TrackWitnesses /\ issuer.index > 0 THEN issuer.term ELSE 0,
                     !.renewedAcrossElection = @ \/ (s.signedTerm > 0 /\ s.signedTerm < issuer.term),
                     !.deposedSigned = @ \/ (TrackWitnesses /\ old /\
                                            (s.now < OrdinaryDeadline \/ CarryLive)),
                     !.deposed = IF @.index <= issuer.index THEN NoSigner ELSE @]

ObserveTerm ==
    /\ s.deposed # NoSigner
    /\ s' = [s EXCEPT !.deposed = NoSigner]

(* Each round is an atomic blocking set with one challenge and deadline.
   A round extends already-live authority, including continuation after
   ordinary expiry. Old reservations survive a later round until their
   individual deadlines and stop tails expire. *)
Promise(q) ==
    LET deadline == s.now + CarryTicks
        unpinned == \A v \in q: s.pins[v] = {}
    IN /\ s.carry.rounds < PromiseRounds /\ ~LossChosen
       /\ s.now < OrdinaryDeadline \/ CarryLive
       /\ deadline > Max(OrdinaryDeadline, s.carry.deadline)
       /\ Cardinality(q) = 2
       /\ IF unpinned \/ Mutation = "promise-ignores-pins"
          THEN s' = [s EXCEPT !.carry.rounds = @ + 1,
                              !.carry.deadline = deadline,
                              !.carry.reserved = [v \in Voters |->
                                  IF v \in q THEN deadline+StopTicks ELSE @[v]],
                              !.chainedPromise = @ \/ (TrackWitnesses /\ s.now >= OrdinaryDeadline)]
          ELSE /\ TrackWitnesses /\ ~s.refusedPromise /\ s.now >= OrdinaryDeadline
               /\ s' = [s EXCEPT !.refusedPromise = TRUE]

Fault(v, kind) ==
    LET current == IF s.suffix[v].kind = "loss" THEN {Pin(s.suffix[v])} ELSE {}
        restarted == kind = "crash" /\ v = s.leader
        recovered == IF kind = "snapshot" THEN ApplyThrough(v, Len(s.chosen)) ELSE s
        retained == CASE kind = "crash" /\ Mutation = "volatile-pin" -> {}
                      [] kind = "snapshot" /\ Mutation = "snapshot-drops-history" -> recovered.pins[v] \cap current
                      [] OTHER -> recovered.pins[v]
    IN /\ s.fault.kind = "none"
       /\ s.pins[v] # {} \/
          (v = s.leader /\ (\E i \in (s.applied[v]+1)..Len(s.chosen):
                                  s.chosen[i].kind = "grant"))
       /\ s' = [recovered EXCEPT !.pins[v] = retained,
                 !.matches = IF restarted THEN {} ELSE @,
                 !.deposed = IF kind = "crash" /\ @.voter = v THEN NoSigner ELSE @,
                 !.fault = [kind |-> IF TrackWitnesses THEN kind ELSE "used",
                            leaderRestarted |-> restarted,
                            currentPin |-> TrackWitnesses /\ recovered.pins[v] \cap current # {},
                            historicalPin |-> TrackWitnesses /\ recovered.pins[v] \ current # {}]]

Authorize ==
    /\ s.recorded /\ ~s.replaced
    /\ s' = [s EXCEPT !.replaced = TRUE]

Next ==
    /\ ~s.replaced
    /\ Tick \/ AppendGrant \/ AppendIntent \/ AppendLoss
       \/ Commit \/ Sign(Issuer, FALSE) \/ Sign(s.deposed, TRUE) \/ ObserveTerm \/ Authorize
       \/ (\E q \in SUBSET Voters: Promise(q))
       \/ (\E v \in Voters: Elect(v) \/ Store(v) \/ Apply(v) \/
                             Fault(v, "crash") \/ Fault(v, "snapshot"))

Spec == Init /\ [][Next]_s

PinsExact == \A v \in Voters: s.pins[v] = {p \in s.admitted[v]: p[1] > s.applied[v]}
DurableMajority ==
    \E v \in Voters:
        s.suffix[v].kind = "loss" /\ MajorityOf(Stores(s.suffix[v]), Voters)
MajorityAfterDrain == (DurableMajority \/ LossChosen) => ~CouldHoldLease
RecordedAfterDrain == s.recorded => ~CouldHoldLease
ReplacementAfterDrain == s.replaced => ~CouldHoldLease

CompletedPinsExact == s.replaced => PinsExact
CompletedExactCommit == s.replaced => s.certified
ExactCommit == s.certified
ExactMatch == /\ s.matches \subseteq Stores(Pending)
              /\ (s.matches # {} => Pending # Empty)


(* These restrictions apply only to counterexample searches. The safety
   configuration explores the full bounded transition system. *)
CompletionBounds ==
    CASE Mutation = "none" ->
         IF s.carry.rounds > 0 THEN s.term = 1 /\ s.grants = 0
         ELSE /\ s.signedSend <= 1
              /\ (s.term = 1 => s.grants <= 1)
              /\ (s.term >= 2 /\ s.grants > 0 => s.signedTerm > 0)
              /\ (s.term = 3 => s.renewedAcrossElection)
      [] Mutation = "old-cutoff" -> s.term = 1 /\ s.grants <= 1 /\ s.carry.rounds = 0
      [] Mutation \in {"ignore-reservation", "promise-ignores-pins"} -> s.term = 1 /\ s.grants = 0
      [] Mutation = "skip-install" ->
         /\ s.term <= 2 /\ s.grants = 0 /\ s.carry.rounds = 0
         /\ (Pending.kind \in {"intent", "loss"} \/ LossChosen =>
              s.deposedSigned /\ s.now >= LeaseTicks)
      [] Mutation \in {"drop-overwritten-pin", "snapshot-drops-history"} ->
         s.term <= 2 /\ s.grants = 0 /\ s.carry.rounds = 0
      [] OTHER -> s.term = 1 /\ s.grants = 0 /\ s.carry.rounds = 0

NoCrashRetry ==
    ~(s.replaced /\ s.term = 3 /\ s.renewedAcrossElection /\
      s.fault.kind = "crash" /\ s.fault.historicalPin)
NoSnapshotRetry ==
    ~(s.replaced /\ s.term = 3 /\ s.renewedAcrossElection /\
      s.fault.kind = "snapshot" /\ s.fault.historicalPin)
NoInheritedLoss ==
    ~(s.replaced /\ s.term = 3 /\ s.renewedAcrossElection /\
      s.signedSend > 0 /\ s.fault.currentPin /\ Previous.term < s.lossCommitTerm)
NoDeferredLoss == ~(s.replaced /\ s.deferred)
NoPinnedPromise == ~(s.replaced /\ s.refusedPromise)
NoChainedPromise == ~(s.replaced /\ s.chainedPromise)
NoDeposedGrant == ~(s.replaced /\ s.deposedSigned)
=============================================================================
