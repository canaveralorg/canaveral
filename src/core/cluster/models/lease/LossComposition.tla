--------------------------- MODULE LossComposition ---------------------------
EXTENDS LossPins, LeaseClock, TLC

CONSTANTS Voters, Horizon, Mutation, TrackWitnesses
VARIABLE s

Symmetry == Permutations(Voters)
LeaseTicks == 2
StopTicks == 1
CarryTicks == 3
Wait == DrainBound(LeaseTicks, StopTicks, 0, 1, 1, 0)
MaxSlots == 5
Entry(kind, term, send) == [kind |-> kind, term |-> term, send |-> send]
Empty == Entry("empty", 0, -1)

Init ==
    \E v \in Voters:
        s = [now |-> 0, term |-> 1, leader |-> v, installAge |-> 0,
             chosen |-> <<>>, suffix |-> [w \in Voters |-> Empty],
             matches |-> {}, applied |-> [w \in Voters |-> 0],
             cutoffAge |-> [w \in Voters |-> 0],
             pins |-> [w \in Voters |-> {}], admitted |-> [w \in Voters |-> {}],
             grants |-> 0, lastSigned |-> 0, signedTerm |-> 0, signedSend |-> 0,
             renewedAcrossElection |-> FALSE,
             carry |-> [voters |-> {}, until |-> 0], deferred |-> FALSE,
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
Held(v) == v \in s.carry.voters /\ s.now < s.carry.until

(* A reply can be delayed or dropped. For this single execution, the latest
   signed send stamp dominates all earlier replies. Keep the entire possible
   execution envelope, including the stop tail, regardless of delivery. *)
OrdinaryLive == s.now < s.signedSend + LeaseTicks + StopTicks
CouldHoldLease == OrdinaryLive \/ s.now < s.carry.until
WaitUsed == IF Mutation = "omit-tail" THEN Wait-StopTicks ELSE Wait
Drained ==
    /\ s.installAge >= WaitUsed
    /\ (Mutation = "old-cutoff" \/ s.cutoffAge[s.leader] >= WaitUsed)

(* Once an anchor is drained, its exact age no longer affects admission. *)
Age(age) == IF age < WaitUsed THEN age+1 ELSE age
Tick ==
    /\ s.now < Horizon /\ ~LossChosen
    /\ s' = [s EXCEPT !.now = @ + 1, !.installAge = Age(@),
                     !.cutoffAge = [v \in Voters |-> Age(@[v])]]

(* The committed prefix is shared by construction. Elections choose a
   fresh-enough suffix using a voter majority. Match credit is term-local;
   the candidate may keep an inherited suffix or replace a competing one. *)
Elect(v) ==
    /\ s.term < 3 /\ ~LossChosen
    /\ v # s.leader \/ ~ActiveLeader
    /\ MajorityOf({w \in Voters: s.suffix[w].term <= s.suffix[v].term}, Voters)
    /\ s' = [s EXCEPT !.leader = v, !.term = @ + 1, !.installAge = 0,
                     !.matches = IF s.suffix[v] = Empty THEN {} ELSE {v},
                     !.fault.leaderRestarted = FALSE]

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
                 !.admitted[v] = @ \cup added, !.matches = @ \cup {v}]


(* The grant and inert intent writes abstract a completed replication
   exchange. Commitment, local application and signing still interleave.
   Loss takes the per-voter write path instead. *)
WriteControl(e) ==
    LET written == Write(s.leader, e)
    IN [written EXCEPT !.suffix = [v \in Voters |-> e], !.matches = Voters,
                       !.pins = IF Mutation = "drop-overwritten-pin" THEN
                                   [v \in Voters |-> {p \in written.pins[v]: p[1] # Slot}]
                                ELSE @]

CanAppend ==
    /\ ActiveLeader /\ ~LossChosen /\ Pending = Empty
    /\ Slot <= MaxSlots /\ s.applied[s.leader] = Slot-1

AppendGrant ==
    /\ CanAppend /\ s.grants < 2
    /\ s.now < s.signedSend + LeaseTicks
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
       THEN s' = [s EXCEPT !.matches = Voters]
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
                 !.recorded = @ \/ (\E i \in crossed: s.chosen[i].kind = "loss")]

Apply(v) ==
    /\ s.applied[v] < Len(s.chosen)
    /\ s' = ApplyThrough(v, Len(s.chosen))

Sign ==
    LET i == s.applied[s.leader] IN
    /\ ActiveLeader /\ i > s.lastSigned /\ ~LossChosen
    /\ s.chosen[i].kind = "grant" /\ s.chosen[i].term = s.term
    /\ s.now < s.chosen[i].send + LeaseTicks
    /\ s' = [s EXCEPT !.lastSigned = i, !.signedTerm = IF TrackWitnesses THEN s.term ELSE 0,
                     !.signedSend = s.chosen[i].send,
                     !.renewedAcrossElection = @ \/ (s.signedTerm > 0 /\ s.signedTerm < s.term)]

(* One complete challenge is abstracted as an atomic blocking set of two.
   The round presumes eligible minority contact and a still-running host.
   Its reservations cover the entire physical continuation envelope. *)
Promise(q) ==
    /\ s.carry.voters = {} /\ ~LossChosen
    /\ s.signedSend < s.now /\ s.now < s.signedSend + LeaseTicks
    /\ Cardinality(q) = 2
    /\ \A v \in q: s.pins[v] = {}
    /\ s' = [s EXCEPT !.carry = [voters |-> q, until |-> s.now+CarryTicks]]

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
       \/ Commit \/ Sign \/ Authorize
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
         IF s.carry.voters # {} THEN s.term = 1 /\ s.grants = 0
         ELSE /\ s.signedSend <= 1
              /\ (s.term = 1 => s.grants <= 1)
              /\ (s.term >= 2 => s.signedTerm > 0)
              /\ (s.term = 3 => s.renewedAcrossElection)
      [] Mutation = "old-cutoff" -> s.term = 1 /\ s.grants <= 1 /\ s.carry.voters = {}
      [] Mutation = "ignore-reservation" -> s.term = 1 /\ s.grants = 0
      [] Mutation \in {"drop-overwritten-pin", "snapshot-drops-history"} ->
         s.term <= 2 /\ s.grants = 0 /\ s.carry.voters = {}
      [] OTHER -> s.term = 1 /\ s.grants = 0 /\ s.carry.voters = {}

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
=============================================================================
