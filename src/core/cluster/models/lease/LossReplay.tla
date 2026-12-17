----------------------------- MODULE LossReplay -----------------------------
EXTENDS LossTurnover

(* Term 3 recovers from a follower crash. Its first loss confirmation
   either survives into term 4 or conflicts with the term-4 barrier.
   Keep the same host, clocks, durable logs and pins throughout. *)
VARIABLE r
replayVars == <<s,step,t,r>>

ReplayInit ==
    /\ TurnoverInit /\ ~t.cutoffFirst /\ ~t.deliverFirst
    /\ \E after,inherit,lateCrash,missing \in BOOLEAN, fault \in {"none","intent","loss"}:
        r = [after |-> after, inherit |-> inherit, lateCrash |-> lateCrash,
             fault |-> fault, missing |-> missing,
             row |-> [through |-> 1, cutoff |-> NoSend, pending |-> NoSend],
             spent |-> <<>>, replayRejected |-> FALSE,
             anchor |-> NoSend, resumed |-> NoSend, generation |-> 0,
             sample |-> <<>>, refused |-> FALSE, deferred |-> FALSE,
             stale |-> FALSE, early |-> FALSE]

(* The local clock has an arbitrary positive offset. The applied
   position and the cut-off row move atomically. If the second grant
   has no usable sample, retain the previous floor through restart. *)
LocalNow == Wait+t.clock
GrantApply ==
    /\ TimedApply(3)
    /\ LET i == s.applied[3]+1
           absent == i = 3 /\ r.missing
       IN r' = [r EXCEPT !.row =
              [through |-> i, cutoff |-> IF absent THEN NoSend ELSE LocalNow,
               pending |-> IF absent THEN r.row.cutoff ELSE NoSend]]

CrashGrant ==
    /\ RestartFollower(3)
    /\ UNCHANGED t
    /\ r' = CASE Mutation = "lose-sample" -> [r EXCEPT !.row.cutoff = NoSend]
              [] Mutation = "lose-pending" -> [r EXCEPT !.row.pending = NoSend]
              [] Mutation = "torn-row" -> [r EXCEPT !.row.through = @-1]
              [] OTHER -> r

(* Independently audit the local row against the log and the two
   actual apply times, until the first successful clock rebase. *)
GrantRecovered ==
    (s.applied[3] >= 2 /\ r.anchor = NoSend /\ r.resumed = NoSend) =>
        /\ r.row.through = (IF s.applied[3] = 2 THEN 2 ELSE 3)
        /\ IF r.row.through = 3 /\ r.missing
           THEN r.row.cutoff = NoSend /\ r.row.pending = Wait+2*B
           ELSE r.row.cutoff = Wait+t.cutoffAt[3] /\ r.row.pending = NoSend

RecoverTerm ==
    FirstTerm \o SecondTerm \o <<Action("learn",3,0),Action("grant",3,0),T>> \o
    (IF r.after THEN <<Action("grant",3,0),Action("crash-grant",0,0)>>
     ELSE <<Action("crash-grant",0,0),Action("grant",3,0)>>) \o
    <<Action("apply",3,0),Action("elect",3,2),Action("barrier",0,0),
      Action("store",2,4)>> \o Decide(3,2) \o Acquire(3) \o CatchUp(2) \o
    DelayedAndFresh

(* The first reading is a full wait below the second application time.
   When both samples exist, probe exactly the older floor too. Catch-up
   between reads takes no physical time.
   A new read barrier requires the current applied prefix on the leader
   and current-term contact with a matching majority. *)
ReadBarrier ==
    /\ FreshPredecessor
    /\ MajorityOf(RoundMatches(s.leader,s.term,LeaderLog),Voters)

Anchor(at) ==
    /\ ReadBarrier
    /\ LET floor == CASE s.leader = 2 -> Wait+t.cutoffAt[2]
                      [] r.row.cutoff = NoSend -> r.row.pending
                      [] Mutation = "first-cutoff" -> Wait+2*B
                      [] OTHER -> r.row.cutoff
           valid == at >= floor \/ Mutation = "count-catchup"
       IN r' = [r EXCEPT
                  !.anchor = IF @ = NoSend /\ valid THEN at ELSE @,
                  !.row = IF valid /\ s.leader = 3 /\ @.cutoff = NoSend
                          THEN [@ EXCEPT !.cutoff = at, !.pending = NoSend] ELSE @,
                  !.resumed = IF at = LocalNow THEN t.clock ELSE @]
    /\ UNCHANGED <<s,t>>

(* Only the clock generation changes on a discontinuity. Bind the
   single-use preflight to the exact predecessor and classified entry
   even when the term, leader and target all remain the same. *)
Ticket(kind) ==
    <<r.generation,s.term,s.leader,LeaderLog,Entry(kind,s.term,Host,NoSend)>>
Preflight(kind) ==
    /\ FreshPredecessor /\ (kind = "intent" \/ Last(LeaderLog) = Intent)
    /\ r.anchor # NoSend /\ LocalNow-r.anchor >= Wait
    /\ r.sample = <<>>
    /\ r' = [r EXCEPT !.sample = Ticket(kind)]
    /\ UNCHANGED <<s,t>>
Discontinuity ==
    /\ r' = [r EXCEPT !.generation = @+1,
                       !.anchor = IF Mutation = "keep-anchor" THEN @ ELSE NoSend]
    /\ UNCHANGED <<s,t>>

TryWrite(kind,replay) ==
    LET auth == IF replay THEN r.spent ELSE r.sample
        valid == auth = Ticket(kind)
        accept == valid \/ (Mutation = "reuse-sample" /\ ~replay)
                        \/ (Mutation = "reuse-slot" /\ replay)
    IN /\ FreshPredecessor /\ (kind = "intent" \/ Last(LeaderLog) = Intent)
       /\ auth # <<>>
       /\ IF accept
          THEN /\ AppendLeader(Entry(kind,s.term,Host,NoSend))
               /\ r' = [r EXCEPT !.stale = ~valid, !.spent = auth, !.sample = <<>>,
                                  !.early = t.clock-r.resumed < Wait]
          ELSE /\ UNCHANGED s
               /\ r' = [r EXCEPT !.refused = @ \/ ~replay,
                                  !.replayRejected = @ \/ replay, !.sample = <<>>]
       /\ UNCHANGED t

SampleAction(kind) == Action("preflight",0,kind)
FreshWrite(kind) ==
    <<SampleAction(kind)>> \o
    (IF r.fault = kind
     THEN <<Action("break",0,0),Action(kind,0,0),Action("anchor",0,0),SampleAction(kind)>>
     ELSE <<>>) \o <<Action(kind,0,0)>>

(* Heal the return path after testing the deposed issuer. Voter 1
   catches up through the intent, but never stores the confirmation.
   An extra report from voter 2 is delayed across its election. *)
Attempt ==
    <<Action("low",0,0)>> \o
    (IF r.missing THEN <<>> ELSE <<Action("middle",0,0)>>) \o
    <<Action("anchor",0,0),Action("heal",0,0),
      Action("store",1,3)>> \o Acquire(1) \o <<Action("apply",1,0)>> \o
    FreshWrite("intent") \o <<Action("offer",2,0),Action("offer",1,0)>> \o
    Decide(3,2) \o Acquire(3) \o Acquire(2) \o Acquire(1) \o
    (IF r.inherit THEN <<>> ELSE <<Action("report",2,0)>>) \o
    <<Action("replay",0,0)>> \o FreshWrite("loss") \o
    (IF r.inherit THEN <<Action("offer",2,0),Action("report",2,0)>> ELSE <<>>)

(* Voter 2 wins with voter 1. Its log includes position 7 only if it
   durably accepted the confirmation. Voter 3 reopens on either side
   of the successor's append. No new wait precedes inherited apply. *)
Successor ==
    <<Action("elect",2,1),Action("barrier",0,0),Action("receive",2,0)>> \o
    (IF r.lateCrash THEN <<>> ELSE <<Action("restart",3,0)>>) \o
    <<Action("store",3,IF r.inherit THEN 7 ELSE 6)>> \o
    (IF r.lateCrash THEN <<Action("restart",3,0)>> ELSE <<>>) \o
    Decide(2,3) \o Acquire(2)

InheritedApply ==
    <<Action("apply",2,0)>> \o Acquire(3) \o <<Action("apply",3,0)>>

(* A probe for the term-4 barrier races the next intent. It is an
   authentic same-term match for the wrong frontier. The retry cannot
   use it. Delay voter 3's application of the conflict until after
   the first attempt to store that retry. *)
Retry ==
    <<Action("report",3,0),Action("anchor",0,0)>> \o WaitTicks \o
    <<Action("old",0,0),SampleAction("intent"),Action("intent",0,0),
      Action("defer",3,0)>> \o Exchange(2) \o
    <<Action("receive",3,0),Action("probe",0,0)>> \o
    Acquire(3) \o <<Action("offer",3,0)>> \o Exchange(3) \o
    <<Action("commit",0,0)>> \o Acquire(2) \o Acquire(3) \o
    <<SampleAction("loss"),Action("loss",0,0),Action("offer",3,0)>> \o
    Decide(2,3) \o Acquire(2) \o Acquire(3)

ReplaySchedule ==
    RecoverTerm \o Attempt \o Successor \o (IF r.inherit THEN InheritedApply ELSE Retry)

ReplayAction(a) ==
    LET op == a[1] IN
    CASE op = "grant" -> GrantApply
      [] op = "crash-grant" -> CrashGrant
      [] op = "middle" -> Anchor(Wait+2*B)
      [] op = "replay" -> TryWrite("loss",TRUE)
      [] op = "elect" /\ s.term = 3 ->
           /\ Install(a[2],a[3])
           /\ r' = [r EXCEPT !.anchor = NoSend, !.generation = @+1]
      [] op = "probe" ->
           /\ IF ENABLED Commit THEN Commit ELSE UNCHANGED s
           /\ UNCHANGED <<t,r>>
      [] op = "low" -> Anchor(LocalNow-Wait)
      [] op = "anchor" -> Anchor(LocalNow)
      [] op = "preflight" -> Preflight(a[3])
      [] op = "break" -> Discontinuity
      [] op \in {"intent","loss"} -> TryWrite(op,FALSE)
      [] op = "heal" -> /\ t' = [t EXCEPT !.partitioned = FALSE]
                        /\ UNCHANGED <<s,r>>
      [] op = "defer" -> /\ Offer(3) /\ UNCHANGED t
                         /\ r' = [r EXCEPT !.deferred = TRUE]
      [] op = "old" -> TryOldIntent /\ UNCHANGED <<t,r>>
      [] OTHER -> /\ TurnoverAction(a) /\ UNCHANGED r

(* At the deferred offer even the earlier barrier credit must be gone.
   Only voter 2 can supply valid credit before conflict apply. *)
Deferral ==
    (r.deferred /\ s.applied[3] = 6) =>
        /\ s.logs[3] = Through(LeaderLog,7) /\ s.logs[3][7].kind = "barrier"
        /\ Reporters(s.credits) \subseteq {2} /\ (s.mail[3] = NoReport \/ Len(s.mail[3].through) = 7)
        /\ Cardinality(s.pins[3]) = 1 /\ s.records[3] = {}

SampleBound == ~r.stale
FullWait == ~r.early

ReplayComplete ==
    /\ step = Len(ReplaySchedule) /\ s.term = 4 /\ s.leader = 2
    /\ r.replayRejected /\ s.rejectedOld /\ r.refused = (r.fault # "none")
    /\ s.renewedLate /\ t.accepted = {1,2} /\ t.fresh = "refused"
    /\ IF r.inherit
       THEN /\ s.installAge = 0 /\ Frontier = 8 /\ s.chosen[8] = BarrierEntry(4)
            /\ s.chosen[7].kind = "loss"
       ELSE /\ r.deferred /\ Frontier = 9 /\ s.chosen[7] = BarrierEntry(4)
            /\ s.chosen[9].kind = "loss"
    /\ {p[1]: p \in s.history[3]} = (IF r.inherit THEN {7} ELSE {7,9})
    /\ \A v \in {2,3}:
        /\ s.applied[v] = Frontier /\ s.pins[v] = {}
        /\ s.records[v] = {Through(s.chosen,IF r.inherit THEN 7 ELSE 9)}

ReplayNext ==
    \/ /\ step < Len(ReplaySchedule)
       /\ LET a == ReplaySchedule[step+1] IN
          \/ /\ ReplayAction(a) /\ step' = step+1
          \/ /\ a[1] = "preflight" /\ r.anchor # NoSend /\ LocalNow-r.anchor < Wait
             /\ \E dc \in A..B: TimedTick(A,dc)
             /\ UNCHANGED <<r,step>>
    \/ /\ ReplayComplete /\ UNCHANGED replayVars

ReplaySpec == ReplayInit /\ [][ReplayNext]_replayVars

NoCrashBeforeRetry == ~(ReplayComplete /\ ~r.inherit /\ ~r.after /\ ~r.lateCrash /\ r.fault = "intent")
NoCrashAfterRetry == ~(ReplayComplete /\ ~r.inherit /\ r.after /\ r.missing /\ r.lateCrash /\ r.fault = "loss")
NoRecoveredInheritance == ~(ReplayComplete /\ r.inherit /\ r.after /\ ~r.lateCrash /\ r.fault = "loss")
NoLiveRecovery == ~(s.term = 3 /\ s.renewedLate /\ r.anchor = LocalNow /\ r.missing /\ r.after /\ HostLive)
=============================================================================
