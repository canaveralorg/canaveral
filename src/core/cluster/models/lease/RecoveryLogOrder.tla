-------------------------- MODULE RecoveryLogOrder --------------------------
EXTENDS Naturals, FiniteSets, Sequences, RecoveryLogIds
CONSTANTS HigherTerm, Mutation
VARIABLES step, votes, logs, acknowledged, powered, frozen, seed

Voters == 1..4
Lower == 1
Higher == 4
Survivors == {Lower, Higher}
Lost == Voters \ Survivors
Base == <<6, 3, 10>>
LowerEntry(index) == <<7, Lower, index>>
HigherEntry(index) == <<HigherTerm, Higher, index>>
Last(l) == IF l = <<>> THEN Base ELSE l[Len(l)]
RecoveryOrder(a,b) ==
    CASE Mutation = "index-only" -> a[3] >= b[3]
      [] Mutation = "term-then-index" -> a[1] > b[1] \/ (a[1] = b[1] /\ a[3] >= b[3])
      [] OTHER -> LogIdAtLeast(a,b)
Majority(q) == Cardinality(q) * 2 > Cardinality(Voters)

Init ==
    /\ step = 0
    /\ votes = [v \in Voters |-> <<6, 3, 0>>]
    /\ logs = [v \in Voters |-> <<>>]
    /\ acknowledged = {}
    /\ powered = Voters
    /\ frozen = [v \in Survivors |-> <<>>]
    /\ seed = 0

(* The candidates have the same term but different leader IDs. Both use the
   actual OpenRaft ordering for vote freshness, including under mutations. *)
Elect(c,q,at) ==
    /\ step = at
    /\ Majority(q) /\ c \in q /\ q \subseteq powered
    /\ LET nextVote == <<votes[c][1] + 1,c,0>>
       IN /\ \A v \in q: LogIdAtLeast(nextVote, votes[v]) /\ LogIdAtLeast(Last(logs[c]), Last(logs[v]))
          /\ votes' = [v \in Voters |-> IF v \in q THEN nextVote ELSE votes[v]]
    /\ UNCHANGED <<logs, acknowledged, powered, frozen, seed>>

LocalAppend ==
    /\ step = 1
    /\ logs' = [logs EXCEPT ![Lower] = <<LowerEntry(11),LowerEntry(12),LowerEntry(13)>>]
    /\ UNCHANGED <<votes, acknowledged, powered, frozen, seed>>

(* In the later-term case the candidate first learns the earlier vote,
   without receiving the earlier leader's local suffix. *)
HearVote ==
    /\ HigherTerm = 8 /\ step = 2
    /\ \E v \in Lost: votes' = [votes EXCEPT ![Higher] = votes[v]]
    /\ UNCHANGED <<logs, acknowledged, powered, frozen, seed>>

Offset == HigherTerm - 7
StoreAndAcknowledge ==
    /\ step = 3 + Offset
    /\ LET q == {Higher} \cup Lost
       IN /\ Majority(q)
          /\ \A v \in q: votes[v] = <<HigherTerm,Higher,0>>
          /\ logs' = [v \in Voters |->
                        IF v \in q THEN <<HigherEntry(11),HigherEntry(12)>> ELSE logs[v]]
    /\ acknowledged' = {HigherEntry(12)}
    /\ UNCHANGED <<votes, powered, frozen, seed>>

PowerOffAndFreeze ==
    /\ step = 4 + Offset
    /\ powered' = Survivors
    /\ frozen' = [v \in Survivors |-> logs[v]]
    /\ UNCHANGED <<votes, logs, acknowledged, seed>>

Recover ==
    /\ step = 5 + Offset
    /\ powered = Survivors
    /\ \A q \in SUBSET Voters: Majority(q) => q \cap Survivors # {}
    /\ seed' \in {c \in Survivors:
                    \A v \in Survivors: RecoveryOrder(Last(frozen[c]), Last(frozen[v]))}
    /\ UNCHANGED <<votes, logs, acknowledged, powered, frozen>>

Next ==
    /\ step' = step + 1
    /\ \/ Elect(Lower,{Lower} \cup Lost,0)
       \/ LocalAppend
       \/ HearVote
       \/ Elect(Higher,{Higher} \cup Lost,2 + Offset)
       \/ StoreAndAcknowledge
       \/ PowerOffAndFreeze
       \/ Recover
vars == <<step,votes,logs,acknowledged,powered,frozen,seed>>
Spec == Init /\ [][Next]_vars
AcknowledgedWriteSurvives ==
    seed # 0 => acknowledged \subseteq {frozen[seed][i] : i \in 1..Len(frozen[seed])}
=============================================================================
