-------------------------- MODULE RecoveryFrontier --------------------------
EXTENDS Naturals, FiniteSets, Sequences, RecoveryLogIds
CONSTANTS Scenario, Mutation
VARIABLE s

Pair == Scenario = "pair"
Old == IF Pair THEN {1,2} ELSE {1,2,3,4}
New == {2,3,5,6,7}
Survivors == IF Pair THEN {1} ELSE {1,4}
Lost == Old \ Survivors
Nodes == IF Pair THEN Old ELSE Old \cup New
Majority(q, roster) == 2 * Cardinality(q \cap roster) > Cardinality(roster)
Cut == \A q \in SUBSET Old: Majority(q, Old) => q \cap Survivors # {}

Base == <<6, 2, 10, "base">>
Write == <<7, 2, 11, "write">>
Joint == <<7, 2, 11, "joint">>
Final == <<7, 2, 12, "final">>
Empty == [base |-> Base, suffix |-> <<>>, applied |-> 10]
Entries(l) == {l.base} \cup {l.suffix[i]: i \in 1..Len(l.suffix)}
Last(l) == IF l.suffix = <<>> THEN l.base ELSE l.suffix[Len(l.suffix)]
FrozenEntries == UNION {Entries(s.receipts[v]): v \in Survivors}
Unstable(e) == e[4] \in {"joint", "final"}
HasTransition == \E e \in FrozenEntries: Unstable(e)

Init ==
    s = [stage |-> "online", roster |-> "old", jointCopies |-> {}, powered |-> Nodes,
         pairLinks |-> {<<1,2>>, <<2,1>>},
         logs |-> [v \in Nodes |-> Empty], acknowledged |-> {},
         receipts |-> [v \in Survivors |-> Empty], seeded |-> FALSE, replayed |-> {},
         elapsed |-> FALSE, oldRunning |-> ~Pair, started |-> FALSE]

(* The follower stores the entry before the split. Its success response can
   reach the leader, but the leader's commit notification cannot return. *)
StorePair ==
    /\ Pair /\ s.stage = "online"
    /\ <<2,1>> \in s.pairLinks
    /\ s' = [s EXCEPT !.stage = "stored",
                      !.logs = [v \in Old |-> [Empty EXCEPT !.suffix = <<Write>>]]]

SplitPair ==
    /\ Pair /\ s.stage = "stored"
    /\ s' = [s EXCEPT !.stage = "one-way", !.pairLinks = @ \ {<<2,1>>}]

AcknowledgePair ==
    /\ Pair /\ s.stage = "one-way"
    /\ <<1,2>> \in s.pairLinks
    /\ Majority({v \in Old: Write \in Entries(s.logs[v])}, Old)
    /\ s' = [s EXCEPT !.stage = "acknowledged", !.acknowledged = {Write}, !.logs[2].applied = 11]

LearnPairCommit ==
    /\ Pair /\ s.stage = "acknowledged"
    /\ <<2,1>> \in s.pairLinks /\ s.logs[1].applied < 11
    /\ s' = [s EXCEPT !.logs[1].applied = 11]

(* Durable joint evidence can precede knowledge of its commit. Its copies
   hit both write majorities. Moving it into a snapshot base retains it. *)
StoreJoint(q) ==
    /\ ~Pair /\ s.stage = "online"
    /\ q \subseteq Nodes /\ Majority(q, Old) /\ Majority(q, New)
    /\ s' = [s EXCEPT !.stage = "joint-stored", !.jointCopies = q,
                    !.logs = [v \in Nodes |->
                        IF v \in q THEN [Empty EXCEPT !.suffix = <<Joint>>] ELSE Empty]]

LearnJoint ==
    /\ s.stage = "joint-stored"
    /\ s' = [s EXCEPT !.stage = "joint-applied", !.roster = "joint"]

(* Finalization abstracts the old seal and joint write quorum. Lemmas about
   how they are produced remain in JointLease. The new list can now act alone. *)
Finalize(q) ==
    /\ s.stage = "joint-applied"
    /\ q \subseteq Nodes /\ Majority(q, Old) /\ Majority(q, New)
    /\ s' = [s EXCEPT !.stage = "final", !.roster = "new",
                    !.logs = [v \in Nodes |->
                        IF v \in q THEN [Empty EXCEPT !.base = Joint, !.suffix = <<Final>>, !.applied = 12]
                        ELSE s.logs[v]]]

PowerOffAndFreeze ==
    /\ s.stage \in {"acknowledged", "joint-stored", "joint-applied", "final"}
    /\ s' = [s EXCEPT !.stage = "frozen", !.powered = Nodes \ Lost,
                    !.receipts = [v \in Survivors |-> s.logs[v]]]

CanRenewOld ==
    CASE s.roster = "new" -> Majority(s.powered, New)
      [] s.roster = "joint" -> Majority(s.powered, Old) /\ Majority(s.powered, New)
      [] OTHER -> Majority(s.powered, Old)

(* The drain abstracts the duration measured from complete surrender.
   The real old roster can still renew when the claimed roster was stale. *)
Drain ==
    /\ s.stage = "frozen" /\ ~s.elapsed
    /\ s' = [s EXCEPT !.elapsed = TRUE, !.oldRunning = @ /\ CanRenewOld]

Seed ==
    /\ s.stage = "frozen" /\ s.elapsed /\ ~s.seeded /\ Cut
    /\ ~HasTransition \/ Mutation = "ignore-membership"
    /\ LET l == s.receipts[CHOOSE v \in Survivors: \A w \in Survivors:
                   LogIdAtLeast(Last(s.receipts[v]), Last(s.receipts[w]))]
       IN /\ Mutation # "refuse-ambiguity" \/ l.applied = Last(l)[3]
          /\ s' = [s EXCEPT !.seeded = TRUE,
                       !.replayed = IF Mutation = "highest-applied"
                                    THEN {e \in Entries(l): e[3] <= l.applied}
                                    ELSE Entries(l)]

Start ==
    /\ s.seeded /\ ~s.started
    /\ s' = [s EXCEPT !.started = TRUE]

Next ==
    \/ StorePair \/ SplitPair \/ AcknowledgePair \/ LearnPairCommit
    \/ \E q \in SUBSET Nodes: StoreJoint(q) \/ Finalize(q)
    \/ LearnJoint \/ PowerOffAndFreeze \/ Drain \/ Seed \/ Start
Spec == Init /\ [][Next]_s /\ WF_s(Drain) /\ WF_s(Seed)

AcknowledgedWriteSurvives == s.seeded => s.acknowledged \subseteq s.replayed
JointWitness == s.stage = "frozen" /\ s.jointCopies # {} => Joint \in FrozenEntries
Physical ==
    (IF s.oldRunning THEN {<<1,0>>} ELSE {}) \cup (IF s.started THEN {<<1,1>>} ELSE {})
SingleExecution == Cardinality(Physical) <= 1

RecoveryCompletes == (s.stage = "frozen") ~> s.seeded
NoPairSeed == ~s.seeded
NoFrozenJoint == ~(s.stage = "frozen" /\ s.jointCopies # {} /\ s.roster = "old")
=============================================================================
