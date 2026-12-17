----------------------------- MODULE LossCommit -----------------------------
EXTENDS Integers, LossPins, LeaseClock

CONSTANTS Scenario, Horizon, Mutation
VARIABLES s, step
vars == <<s,step>>

(* One epoch, one fixed roster and one protected execution on a host-only
   incarnation. The common first entry is an already applied term-1
   barrier. Initial host authority predates this installation anchor.
   No ordinary renewal in the projected suffix has been applied yet. *)
Voters == 1..3
Host == 4
Epoch == 1
MaxEntries == CASE Scenario = "recovery" -> 9
                [] Scenario = "turnover" -> 7
                [] Scenario = "phased" -> 5
                [] Scenario = "renewed" -> 4
                [] OTHER -> 3
NoSend == -1
D == 3
S == 1
L == 1
A == 1
B == 2
E == 2
Wait == DrainBound(D,S,L,A,B,E)
WaitUsed ==
    CASE Mutation = "omit-wake-error" -> Wait-E
      [] Mutation = "omit-stop-tail" -> Wait-B*S
      [] OTHER -> Wait

Entry(kind,term,subject,send) ==
    [kind |-> kind, term |-> term, subject |-> subject, send |-> send]
BarrierEntry(term) == Entry("barrier",term,0,NoSend)
Base == <<BarrierEntry(1)>>
NoReport == [voter |-> 0, leader |-> 0, term |-> 0, epoch |-> 0, through |-> <<>>]
NoProof == [leader |-> 0, term |-> 0, through |-> <<>>, reports |-> {}]

Init ==
    /\ step = 0
    /\ s = [leader |-> 1, term |-> 1, terms |-> [v \in Voters |-> 1],
         logs |-> [v \in Voters |-> Base], mail |-> [v \in Voters |-> NoReport],
         credits |-> <<>>, proof |-> NoProof, chosen |-> Base,
         learned |-> [v \in Voters |-> Base], applied |-> [v \in Voters |-> 1],
         pins |-> [v \in Voters |-> {}], history |-> [v \in Voters |-> {}],
         records |-> [v \in Voters |-> {}],
         ticks |-> 0, hostNow |-> 0, deadline |-> D, tail |-> 0,
         sleep |-> "awake", wakeError |-> FALSE,
         installAge |-> 0, cutoffAge |-> [v \in Voters |-> Wait],
         send |-> NoSend, signed |-> FALSE, packet |-> NoSend, renewedLate |-> FALSE,
         rejectedOld |-> FALSE, rejectedAlias |-> FALSE]

LeaderLog == s.logs[s.leader]
Frontier == Len(LeaderLog)
Through(log,i) == SubSeq(log,1,i)
Last(log) == log[Len(log)]
Max(a,b) == IF a >= b THEN a ELSE b
Age(age,increment) == IF age+increment >= Wait THEN Wait ELSE age+increment
HasKind(log,kind) == \E i \in DOMAIN log: log[i].kind = kind
HostLive == s.hostNow < s.deadline \/ s.tail > 0

(* A real tick advances the host at dh and the per-replica controller
   ages at dc. The two rates vary independently. Controller ages share
   the tick increment, without sharing their installation/apply anchors.
   Expiry starts the worst-case L+S real-tick tail at the end of its tick. *)
Tick(dh,dc) ==
    /\ s.ticks < Horizon
    /\ s' = [s EXCEPT !.ticks = @+1, !.hostNow = @+dh,
                       !.tail = StopTail(Remaining(s.deadline,s.hostNow),@,dh,L+S),
                       !.installAge = Age(@,dc),
                       !.cutoffAge = [v \in Voters |-> Age(@[v],dc)]]

Sleep ==
    /\ s.sleep = "awake" /\ s.hostNow < s.deadline
    /\ s' = [s EXCEPT !.sleep = "paused"]

Wake ==
    /\ s.sleep = "paused"
    /\ s' = [s EXCEPT !.sleep = IF s.hostNow < s.deadline THEN "resumed" ELSE "expired"]

(* A forward controller wake correction is accounted for once. It
   supplies no host elapsed time and does not discharge the stop tail. *)
WakeError ==
    /\ ~s.wakeError
    /\ s' = [s EXCEPT !.wakeError = TRUE, !.installAge = Age(@,E),
                       !.cutoffAge = [v \in Voters |-> Age(@[v],E)]]

Request ==
    /\ s.send = NoSend /\ s.sleep # "paused" /\ s.hostNow < s.deadline
    /\ s' = [s EXCEPT !.send = s.hostNow]

FreshPredecessor ==
    /\ Frontier = s.applied[s.leader]
    /\ Last(LeaderLog).term = s.term

(* The guard and the assigned-index write are one durable transition.
   Keep the full historical prefix with each (index, subject) pin. A
   prefix overwrite cannot delete a historical admission. *)
NewPins(before,after) ==
    {<<i,after[i].subject,Through(after,i)>> : i \in LossWrites(before,after)}
Write(v,log,newTerm) ==
    LET added == NewPins(s.logs[v],log)
        unresolved == s.pins[v] \cup added
    IN s' = [s EXCEPT !.logs[v] = log, !.terms[v] = newTerm,
                       !.pins[v] = IF Mutation = "forget-overwrite"
                                   THEN {p \in unresolved: Prefix(p[3],log)}
                                   ELSE unresolved,
                       !.history[v] = @ \cup added,
                       !.credits = IF v = s.leader /\ Mutation # "keep-credits"
                                   THEN <<>> ELSE @]

AppendLeader(entry) ==
    /\ Frontier < MaxEntries
    /\ Write(s.leader,LeaderLog \o <<entry>>,s.term)

AppendRenewal ==
    /\ FreshPredecessor /\ s.send # NoSend
    /\ ~HasKind(LeaderLog,"loss")
    /\ (~HasKind(LeaderLog,"renewal") \/
        (Scenario \in {"turnover","recovery"} /\ Frontier = 2 /\ Last(LeaderLog).send < s.send))
    /\ AppendLeader(Entry("renewal",s.term,Host,s.send))

AppendLoss ==
    /\ FreshPredecessor /\ ~HasKind(LeaderLog,"loss")
    /\ (Mutation = "skip-install-wait" \/ s.installAge >= WaitUsed)
    /\ (Mutation = "ignore-grant-cutoff" \/ s.cutoffAge[s.leader] >= WaitUsed)
    /\ AppendLeader(Entry("loss",s.term,Host,NoSend))

AppendBarrier ==
    /\ Last(LeaderLog).term < s.term
    /\ AppendLeader(BarrierEntry(s.term))

AtLeastAsFresh(candidate,voter) ==
    LET mine == s.logs[candidate]
        theirs == s.logs[voter]
    IN Last(mine).term > Last(theirs).term \/
       (Last(mine).term = Last(theirs).term /\ Len(mine) >= Len(theirs))

(* Each scheduled election is atomic. It uses a majority
   satisfying Raft's log freshness rule and persists that term at those
   voters. Elections, active leadership and pre-election traffic are
   serialized. In-flight reports survive. No committed-prefix oracle
   is used to qualify the candidate. *)
Elect(candidate,other) ==
    LET votes == {candidate,other} IN
    /\ (s.term = 1 \/ (Scenario = "turnover" /\ s.term = 2) \/
        (Scenario = "recovery" /\ s.term \in 2..3))
    /\ candidate # s.leader
    /\ MajorityOf(votes,Voters)
    /\ \A v \in votes: AtLeastAsFresh(candidate,v)
    /\ s' = [s EXCEPT !.leader = candidate, !.term = @+1,
                       !.terms = [v \in Voters |-> IF v \in votes THEN s.term+1 ELSE @[v]],
                       !.credits = <<>>, !.installAge = 0]

TermNotice(v) ==
    /\ s.terms[v] < s.term
    /\ s' = [s EXCEPT !.terms[v] = s.term]

(* The follower drops its outstanding response. Its durable log, commit
   and apply positions and historical pins survive. History is the oracle. *)
RestartFollower(v) ==
    /\ v # s.leader
    /\ s' = [s EXCEPT !.mail[v] = NoReport,
                       !.pins[v] = IF Mutation = "volatile-pin" THEN {} ELSE @]

StoreAppend(v,previous) ==
    LET incoming == Merge(s.logs[v],previous,SubSeq(LeaderLog,previous+1,Frontier))
    IN /\ v # s.leader
       /\ previous \in 1..Frontier
       /\ Prefix(Through(LeaderLog,previous),s.logs[v])
       /\ Prefix(s.learned[v],incoming)
       /\ incoming # s.logs[v]
       /\ Write(v,incoming,s.term)

(* A current-term prefix request returns the actual durable prefix up
   to the requested index. It can report different bytes. Only the
   receiver decides whether those bytes credit its exact append.
   Self-storage uses the same durable evidence and voter identity. *)
Report(v) ==
    /\ s.terms[v] = s.term /\ s.mail[v] = NoReport
    /\ Frontier <= Len(s.logs[v])
    /\ s' = [s EXCEPT !.mail[v] =
                 [voter |-> v, leader |-> s.leader, term |-> s.terms[v],
                  epoch |-> Epoch, through |-> Through(s.logs[v],Frontier)]]

InScope(report,leader,term) ==
    report.voter \in Voters /\ report.epoch = Epoch /\
    report.leader = leader /\ report.term = term

Support(report,leader,term,log) ==
    InScope(report,leader,term) /\ report.through = log

Reporters(reports) == {reports[i].voter: i \in DOMAIN reports}

Receive(v) ==
    LET report == s.mail[v]
        scoped == InScope(report,s.leader,s.term)
        exact == report.through = LeaderLog
        eligible ==
            /\ (scoped \/ Mutation = "stale-receipt")
            /\ (exact \/ (Mutation = "index-only-receipt" /\ Len(report.through) = Frontier)
                      \/ (Mutation = "short-receipt" /\ Prefix(report.through,LeaderLog)))
            /\ (Mutation = "duplicate-receipt" \/ v \notin Reporters(s.credits))
            /\ Len(s.credits) < 2
    IN /\ report # NoReport
       /\ s' = [s EXCEPT !.mail[v] = NoReport,
                          !.credits = IF eligible THEN Append(@,report) ELSE @,
                          !.rejectedOld = @ \/ (~scoped /\ ~eligible),
                          !.rejectedAlias = @ \/ (scoped /\ ~exact /\
                                                   Len(report.through) = Frontier /\ ~eligible)]

(* Count accepted receipts. ExactCommit independently checks the
   distinct voters behind the tally against their durable prefixes. *)
Commit ==
    /\ Len(s.chosen) < Frontier /\ Last(LeaderLog).term = s.term
    /\ 2 * Len(s.credits) > Cardinality(Voters)
    /\ s' = [s EXCEPT !.chosen = LeaderLog,
                       !.proof = [leader |-> s.leader, term |-> s.term,
                                  through |-> LeaderLog,
                                  reports |-> {s.credits[i]: i \in DOMAIN s.credits}]]

(* Learn is an exact notification from the derived commit frontier.
   It can be delayed independently of durable storage and application. *)
Learn(v) ==
    /\ Len(s.learned[v]) < Len(s.chosen) /\ Prefix(s.chosen,s.logs[v])
    /\ s' = [s EXCEPT !.learned[v] = s.chosen,
                       !.pins[v] = IF Mutation = "retire-on-learn"
                                   THEN {p \in @: p[1] > Len(s.chosen)} ELSE @]

Apply(v) ==
    LET i == s.applied[v]+1
        resolved == {p \in s.pins[v]: p[1] = i}
    IN /\ i <= Len(s.learned[v])
       /\ LET entry == s.learned[v][i] IN
          s' = [s EXCEPT !.applied[v] = i,
                         !.pins[v] =
                            IF Mutation = "retire-by-target"
                            THEN {p \in @: p[2] \notin Targets(resolved)}
                            ELSE ApplyPins(@,i),
                         !.cutoffAge[v] = IF entry.kind = "renewal" THEN 0 ELSE @,
                         !.records[v] =
                            IF entry.kind = "loss" /\ entry.subject = Host
                            THEN @ \cup {Through(s.learned[v],i)}
                            ELSE IF Mutation = "record-conflict"
                                 THEN @ \cup {p[3]: p \in resolved}
                                 ELSE @]

(* A leader can sign only its own-term renewal after applying it. The
   packet retains the immutable request's original host-clock send
   stamp. Fresh contact at signing is outside this timing projection. *)
Sign ==
    /\ ~s.signed
    /\ \E i \in 1..s.applied[s.leader]:
         LET entry == LeaderLog[i] IN
         /\ entry.kind = "renewal" /\ entry.term = s.term
         /\ s' = [s EXCEPT !.signed = TRUE, !.packet = entry.send]

DeliverGrant ==
    /\ s.packet # NoSend /\ s.sleep # "paused"
    /\ s' = [s EXCEPT !.packet = NoSend,
            !.deadline = IF s.hostNow < @ THEN Max(@,s.packet+D) ELSE @,
            !.renewedLate = @ \/ (s.packet < s.hostNow /\ s.hostNow < s.deadline /\
                                    s.deadline < s.packet+D)]

(* Check at the durable majority, even before a leader receives either
   response. In these bounds the elected log carries every chosen loss. *)
StoredLoss ==
    \E i \in DOMAIN LeaderLog:
        /\ LeaderLog[i].kind = "loss"
        /\ MajorityOf({v \in Voters: Prefix(Through(LeaderLog,i),s.logs[v])},Voters)
Guarantee == ~HostLive \/ (~StoredLoss /\ ~HasKind(s.chosen,"loss"))

ExactCredits ==
    \A i \in DOMAIN s.credits: Support(s.credits[i],s.leader,s.term,LeaderLog)

ExactCommit ==
    IF s.proof = NoProof THEN s.chosen = Base
    ELSE /\ s.proof.through = s.chosen /\ Last(s.chosen).term = s.proof.term
         /\ MajorityOf({v \in Voters:
                          /\ s.terms[v] >= s.proof.term /\ Prefix(s.chosen,s.logs[v])
                          /\ \E report \in s.proof.reports:
                                 report.voter = v /\
                                 Support(report,s.proof.leader,s.proof.term,s.chosen)},Voters)

PrefixAgreement ==
    /\ Prefix(s.chosen,LeaderLog)
    /\ \A v \in Voters:
           /\ s.applied[v] <= Len(s.learned[v])
           /\ Prefix(s.learned[v],s.chosen) /\ Prefix(s.learned[v],s.logs[v])

PinsExact ==
    \A v \in Voters:
       /\ s.pins[v] = {p \in s.history[v]: p[1] > s.applied[v]}
       /\ \A i \in DOMAIN s.logs[v]:
              (i > s.applied[v] /\ s.logs[v][i].kind = "loss") =>
              <<i,s.logs[v][i].subject,Through(s.logs[v],i)>> \in s.pins[v]

RecordsExact ==
    \A v \in Voters:
       s.records[v] = {Through(s.chosen,i):
                         i \in {j \in 1..s.applied[v]:
                                   s.chosen[j].kind = "loss" /\ s.chosen[j].subject = Host}}

Free ==
    \/ \E dh,dc \in A..B: Tick(dh,dc)
    \/ Sleep \/ Wake \/ WakeError \/ Request
    \/ AppendRenewal \/ AppendLoss \/ Sign \/ DeliverGrant
    \/ \E v \in 1..2:
          \/ (Frontier > Len(s.chosen) /\ Len(s.credits) < 2 /\ Report(v))
          \/ Receive(v) \/ Learn(v) \/ Apply(v)
    \/ \E previous \in 1..Frontier: StoreAppend(2,previous)
    \/ Commit

(* Focus schedules choose the network operations. Wait steps use the
   slow host and fast controller. The free case explores time and
   message interleavings with voter 3 silent in term 1. *)
Action(op,v,pos) == <<op,v,pos>>
T == Action("tick",0,0)
WaitTicks == <<T,T,T,T,T,T>>
Exchange(v) == <<Action("report",v,0),Action("receive",v,0)>>
Decide(leader,follower) ==
    Exchange(leader) \o Exchange(follower) \o <<Action("commit",0,0)>>
Acquire(v) == <<Action("learn",v,0),Action("apply",v,0)>>

Inherited ==
    WaitTicks \o <<Action("loss",0,0),Action("store",2,1),Action("elect",2,3),
                   Action("barrier",0,0),Action("store",3,1)>> \o
    Decide(2,3) \o Acquire(2) \o <<Action("apply",2,0)>> \o
    Acquire(3) \o <<Action("apply",3,0)>>

Overwrite ==
    WaitTicks \o <<Action("report",1,0),Action("loss",0,0),Action("elect",2,3),
                   Action("receive",1,0),Action("barrier",0,0),Action("term",1,0)>> \o
    Exchange(1) \o <<Action("store",3,1)>> \o Decide(2,3) \o Acquire(2) \o
    WaitTicks \o <<Action("loss",0,0),Action("store",1,1),Action("report",1,0),
                   Action("restart",1,0)>> \o Acquire(1) \o
    Decide(2,1) \o Acquire(1)

(* The old leader signs a renewal before the election. Its packet arrives
   under the successor, which applies the renewal a tick after election.
   Five more ticks plus the wake correction drain that later cut-off. *)
Renewed ==
    <<T,Action("request",0,0),Action("renew",0,0),Action("store",2,1)>> \o
    Decide(1,2) \o Acquire(1) \o
    <<Action("sign",0,0),Action("elect",2,3),Action("barrier",0,0),
      Action("store",3,1)>> \o Decide(2,3) \o
    <<T,Action("deliver",0,0)>> \o Acquire(2) \o
    <<Action("apply",2,0),T,T,T,T,T,Action("jump",0,0),
      Action("loss",0,0),Action("store",3,3)>> \o Decide(2,3) \o Acquire(2)

Scheduled(action) ==
    LET op == action[1] v == action[2] pos == action[3] IN
    CASE op = "tick" -> Tick(A,B)
      [] op = "request" -> Request
      [] op = "renew" -> AppendRenewal
      [] op = "sign" -> Sign
      [] op = "deliver" -> DeliverGrant
      [] op = "jump" -> WakeError
      [] op = "restart" -> RestartFollower(v)
      [] op = "loss" -> AppendLoss
      [] op = "store" -> StoreAppend(v,pos)
      [] op = "elect" -> Elect(v,pos)
      [] op = "barrier" -> AppendBarrier
      [] op = "term" -> TermNotice(v)
      [] op = "report" -> Report(v)
      [] op = "receive" -> Receive(v)
      [] op = "commit" -> Commit
      [] op = "learn" -> Learn(v)
      [] op = "apply" -> Apply(v)

Next ==
    IF Scenario = "free" THEN Free /\ UNCHANGED step
    ELSE LET script == CASE Scenario = "inherited" -> Inherited
                         [] Scenario = "overwrite" -> Overwrite
                         [] Scenario = "renewed" -> Renewed
         IN /\ step < Len(script)
            /\ Scheduled(script[step+1])
            /\ step' = step+1

Spec == Init /\ [][Next]_vars

(* Add one of these as an extra invariant to obtain its witness trace. *)
NoDelayedRenewal == ~s.renewedLate
NoWakeInTail == ~(s.sleep = "expired" /\ s.wakeError /\ s.tail > 0)
NoDrainedRenewedCommit == ~(s.renewedLate /\ s.wakeError /\ HasKind(s.chosen,"loss"))
NoOldReceipt == ~s.rejectedOld
NoIndexAlias == ~s.rejectedAlias
NoInheritedCommit ==
    ~(s.term = 2 /\ s.installAge < Wait /\ HasKind(s.chosen,"loss") /\
      s.learned[s.leader] = Base /\ s.applied[s.leader] = 1 /\ s.records[s.leader] = {})
NoInheritedApply ==
    ~(s.term = 2 /\ s.installAge < Wait /\ s.records[s.leader] # {} /\
      s.applied[3] = 3 /\ s.records[3] = s.records[s.leader])
NoRenewedTurnover ==
    ~(s.term = 2 /\ s.renewedLate /\ s.wakeError /\ s.applied[s.leader] = 4 /\
      s.records[s.leader] # {})
NoDoublePin ==
    ~(Cardinality(s.pins[1]) = 2 /\ \E p \in s.pins[1]: ~Prefix(p[3],s.logs[1]))
NoConflictWithRetry ==
    ~(s.applied[1] = 2 /\ s.records[1] = {} /\
      {p[1]: p \in s.history[1]} = {2,3} /\ {p[1]: p \in s.pins[1]} = {3})
NoRetryRecord ==
    ~(s.applied[1] = 3 /\ s.records[1] # {} /\ {p[1]: p \in s.history[1]} = {2,3})
=============================================================================
