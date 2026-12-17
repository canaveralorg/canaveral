------------------------------ MODULE LossPhases -----------------------------
EXTENDS LossCommit

(* Keep the store's two entries for each loss. One operation is retried
   after the originating leader loses its uncommitted confirmation.
   Each voter must have applied the exact predecessor before storing a
   classified entry. Barriers can overwrite an unresolved confirmation. *)
Intent == Entry("intent",s.term,Host,NoSend)
EligibleIntent(log,i) ==
    /\ i > 1 /\ log[i-1].kind = "intent"
    /\ log[i-1].term = log[i].term /\ log[i-1].subject = log[i].subject

ProposeIntent ==
    /\ FreshPredecessor /\ s.installAge >= Wait /\ s.cutoffAge[s.leader] >= Wait
    /\ AppendLeader(Intent)
Confirm ==
    /\ Last(LeaderLog) = Intent
    /\ AppendLoss

(* A deferred attempt yields no report or log change. A prefix probe
   can still tell the follower to apply the conflict before retrying. *)
Offer(v) ==
    /\ Last(LeaderLog).kind \in {"intent","loss"}
    /\ IF s.applied[v] = Frontier-1 \/ Mutation = "unapplied-predecessor"
       THEN StoreAppend(v,Frontier-1)
       ELSE UNCHANGED s

(* An attempt to use the old intent after the term-2 barrier should
   have no effect, even when the new leader has completed its wait. *)
TryOldIntent ==
    IF Mutation = "reuse-intent" THEN AppendLoss
    ELSE IF Last(LeaderLog) = Intent THEN Confirm ELSE UNCHANGED s

Phased ==
    WaitTicks \o <<Action("intent",0,0),Action("offer",2,0)>> \o
    Decide(1,2) \o Acquire(1) \o Acquire(2) \o
    <<Action("confirm",0,0),Action("elect",2,3),Action("barrier",0,0),
      Action("store",1,2),Action("restart",1,0)>> \o
    Decide(2,1) \o Acquire(2) \o WaitTicks \o
    <<Action("old",0,0),Action("intent",0,0),Action("offer",1,0)>> \o
    Acquire(1) \o <<Action("offer",1,0)>> \o
    Decide(2,1) \o Acquire(2) \o Acquire(1) \o
    <<Action("confirm",0,0),Action("offer",1,0)>> \o
    Decide(2,1) \o Acquire(2) \o Acquire(1)

PhasedAction(a) ==
    CASE a[1] = "intent" -> ProposeIntent
      [] a[1] = "confirm" -> Confirm
      [] a[1] = "offer" -> Offer(a[2])
      [] a[1] = "old" -> TryOldIntent
      [] OTHER -> Scheduled(a)
PhasedNext ==
    /\ step < Len(Phased)
    /\ PhasedAction(Phased[step+1])
    /\ step' = step+1
PhasedSpec == Init /\ [][PhasedNext]_vars

Assigned ==
    \A v \in Voters:
        \A i \in DOMAIN s.logs[v]:
            /\ s.logs[v][i].kind \in {"intent","loss"} => i <= s.applied[v]+1
            /\ s.logs[v][i].kind = "loss" => EligibleIntent(s.logs[v],i)
NoDeferredIntent ==
    ~(step > 0 /\ Phased[step][1] = "offer" /\
      Last(LeaderLog).kind = "intent" /\ Frontier = 4 /\ s.applied[1] = 2 /\
      Len(s.logs[1]) = 3 /\ Cardinality(s.pins[1]) = 1 /\ s.records[1] = {})
NoConfirmedRetry ==
    ~(step = Len(Phased) /\ s.applied[1] = 5 /\ s.applied[2] = 5 /\
      s.records[1] = {s.chosen} /\ s.records[2] = s.records[1] /\
      {p[1]: p \in s.history[1]} = {3,5} /\ s.pins[1] = {})
=============================================================================
