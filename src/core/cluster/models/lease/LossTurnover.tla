----------------------------- MODULE LossTurnover -----------------------------
EXTENDS LossPhases

VARIABLES t
turnoverVars == <<s,step,t>>

OldLeader == 1
FinalLeader == 3
SecondRenewal == 3
IntentIndex == 6
LossIndex == 7

NoHeartbeat == [nonce |-> 0, send |-> NoSend, receiver |-> 0]
NoRound == [nonce |-> 0, prefix |-> <<>>, term |-> 0, matches |-> {}]

TurnoverInit ==
    /\ Init
    /\ \E cutoffFirst, deliverFirst \in BOOLEAN:
           t = [cutoffFirst |-> cutoffFirst, deliverFirst |-> deliverFirst,
                partitioned |-> FALSE, heartbeat |-> NoHeartbeat, round |-> NoRound,
                grants |-> <<>>, accepted |-> {},
                delivery |-> [grant |-> 0, nonce |-> 0, accepted |-> FALSE],
                fresh |-> "pending", clock |-> 0, installedAt |-> 0,
                cutoffAt |-> [v \in Voters |-> NoSend],
                intentAt |-> NoSend, confirmedAt |-> NoSend]

(* Only the return direction to voter 1 is cut. Host delivery uses a
   separate path. Voters 2 and 3 can elect and report to each other. *)
Link(from,to) == from = to \/ ~t.partitioned \/ to # OldLeader

Partition ==
    /\ ~t.partitioned
    /\ t' = [t EXCEPT !.partitioned = TRUE]
    /\ UNCHANGED s

Heartbeat(nonce,receiver) ==
    /\ t.heartbeat.nonce = nonce-1 /\ s.hostNow < s.deadline
    /\ t' = [t EXCEPT !.heartbeat =
                    [nonce |-> nonce, send |-> s.hostNow, receiver |-> receiver]]
    /\ s' = [s EXCEPT !.send = s.hostNow]

(* A new request opens a round at its receiver. Count the receiver's
   own durable match and the exact durable replies available over both
   directions. A superseding term cannot reply to the old round. *)
RoundMatches(v,term,prefix) ==
    {u \in Voters:
        /\ Link(v,u) /\ Link(u,v)
        /\ s.terms[u] = term /\ Prefix(prefix,s.logs[u])}

Contact(v) ==
    /\ t.heartbeat.receiver = v /\ t.round.nonce # t.heartbeat.nonce
    /\ LET prefix == s.logs[v] term == s.terms[v] IN
       t' = [t EXCEPT !.round =
                    [nonce |-> t.heartbeat.nonce, prefix |-> prefix, term |-> term,
                     matches |-> RoundMatches(v,term,prefix)]]
    /\ UNCHANGED s

(* The same decision runs at voter 1 before and after the elections.
   The receiver cannot consult a global leader oracle. Its own applied
   renewal must match this request and have current round support. *)
TrySign ==
    /\ t.heartbeat.nonce = Len(t.grants)+1
    /\ t.round.nonce = t.heartbeat.nonce
    /\ LET v == t.heartbeat.receiver
           reuse == Mutation = "stale-sign" /\ t.heartbeat.nonce = 3
           round == IF reuse THEN t.grants[2].round ELSE t.round
           request == IF reuse THEN t.grants[2].heartbeat ELSE t.heartbeat
           eligible == /\ round.term = s.terms[v] /\ round.prefix = s.logs[v]
                       /\ s.applied[v] = Len(round.prefix)
                       /\ Last(round.prefix) = Entry("renewal",round.term,Host,request.send)
                       /\ MajorityOf(round.matches,Voters)
       IN t' = [t EXCEPT !.grants = IF eligible
                                    THEN Append(@,[heartbeat |-> t.heartbeat, round |-> round])
                                    ELSE @,
                         !.fresh = IF t.heartbeat.nonce # 3 THEN @
                                   ELSE IF eligible THEN "signed" ELSE "refused"]
    /\ UNCHANGED s

(* The transport retains each signed packet and can deliver a duplicate.
   A legitimate packet from a deposed leader still binds the original
   outstanding request and its original deadline. *)
Deliver(i) ==
    LET grant == t.grants[i]
        expires == grant.heartbeat.send+D
        accepted == /\ s.hostNow < s.deadline /\ s.hostNow < expires
                    /\ (grant.heartbeat = t.heartbeat \/ Mutation = "accept-stale-grant")
        due == IF Mutation = "receipt-deadline" THEN s.hostNow+D ELSE expires
    IN /\ t' = [t EXCEPT !.delivery =
                           [grant |-> i, nonce |-> t.heartbeat.nonce, accepted |-> accepted],
                         !.accepted = IF accepted THEN @ \cup {i} ELSE @]
       /\ s' = [s EXCEPT !.deadline = IF accepted THEN Max(@,due) ELSE @,
                         !.renewedLate = @ \/ (accepted /\ grant.heartbeat.send < s.hostNow /\
                                                 s.deadline < expires)]

TimedTick(dh,dc) ==
    /\ Tick(dh,dc)
    /\ t' = [t EXCEPT !.clock = @+dc]

TimedWakeError ==
    /\ WakeError
    /\ t' = [t EXCEPT !.clock = @+E]

Install(candidate,other) ==
    /\ Link(candidate,other) /\ Link(other,candidate)
    /\ Elect(candidate,other)
    /\ t' = [t EXCEPT !.installedAt = t.clock]

TimedApply(v) ==
    /\ Apply(v)
    /\ LET entry == s.learned[v][s.applied[v]+1] IN
       t' = [t EXCEPT !.cutoffAt[v] = IF entry.kind = "renewal" THEN t.clock ELSE @]

WaitReady == s.installAge >= Wait /\ s.cutoffAge[FinalLeader] >= Wait

TimedIntent ==
    /\ IF Mutation \in {"skip-install-wait","ignore-grant-cutoff"}
       THEN /\ FreshPredecessor
            /\ (Mutation = "skip-install-wait" \/ s.installAge >= Wait)
            /\ (Mutation = "ignore-grant-cutoff" \/ s.cutoffAge[FinalLeader] >= Wait)
            /\ AppendLeader(Intent)
       ELSE ProposeIntent
    /\ t' = [t EXCEPT !.intentAt = t.clock]

(* The probe occurs after the intent is appended, before it is committed
   or applied. A correct confirmation cannot use that predecessor yet. *)
ProbeConfirmation ==
    /\ Last(LeaderLog) = Intent /\ s.applied[s.leader] < Frontier
    /\ IF Mutation = "confirm-before-apply"
       THEN AppendLeader(Entry("loss",s.term,Host,NoSend))
       ELSE IF ENABLED Confirm THEN Confirm ELSE UNCHANGED s
    /\ UNCHANGED t

TimedConfirmation ==
    /\ Confirm
    /\ t' = [t EXCEPT !.confirmedAt = t.clock]

CatchUp(v) ==
    Acquire(v) \o <<Action("apply",v,0),Action("apply",v,0),Action("apply",v,0)>>

Renew(nonce) ==
    <<Action("heartbeat",OldLeader,nonce),Action("renew",0,0),
      Action("store",2,nonce)>> \o Decide(1,2) \o Acquire(1) \o
    <<Action("contact",OldLeader,0),Action("try-sign",0,0)>>

FirstTerm ==
    <<T>> \o Renew(1) \o <<Action("deliver-at",1,0),T>> \o Renew(2)

SecondTerm ==
    <<Action("cut",0,0),Action("elect",2,3),Action("barrier",0,0),
      Action("store",3,1)>> \o Decide(2,3)

(* If voter 3 applies first, use a bounded forward wake correction
   between its local apply and election. This separates the two anchors
   at that replica while the delayed host grant remains usable. *)
ToFinalLeader ==
    IF t.cutoffFirst
    THEN <<T>> \o Acquire(3) \o <<Action("apply",3,0),Action("apply",3,0),
                                  Action("jump",0,0),Action("elect",3,2)>>
    ELSE <<Action("elect",3,2),T>>

FinalBarrier ==
    <<Action("barrier",0,0),Action("store",2,4)>> \o Decide(3,2) \o
    (IF t.cutoffFirst THEN Acquire(3) ELSE CatchUp(3)) \o CatchUp(2)

DelayedAndFresh ==
    <<Action("deliver-at",2,0),Action("heartbeat",OldLeader,3),
      Action("contact",OldLeader,0),Action("try-sign",0,0),Action("deliver-at",2,0)>>

LossDecision ==
    <<Action("timed-intent",0,0),Action("probe-confirm",0,0),Action("offer",2,0)>> \o
    Decide(3,2) \o Acquire(3) \o Acquire(2) \o
    <<Action("timed-confirm",0,0),Action("offer",2,0)>> \o
    Decide(3,2) \o Acquire(3) \o Acquire(2)

TurnoverSchedule ==
    FirstTerm \o SecondTerm \o ToFinalLeader \o
    (IF t.deliverFirst THEN DelayedAndFresh \o FinalBarrier
     ELSE FinalBarrier \o DelayedAndFresh) \o LossDecision

TurnoverAction(action) ==
    LET op == action[1] v == action[2] pos == action[3] IN
    CASE op = "tick" -> TimedTick(A,B)
      [] op = "jump" -> TimedWakeError
      [] op = "heartbeat" -> Heartbeat(pos,v)
      [] op = "try-sign" -> TrySign
      [] op = "deliver-at" -> Deliver(v)
      [] op = "contact" -> Contact(v)
      [] op = "cut" -> Partition
      [] op = "elect" -> Install(v,pos)
      [] op = "apply" -> TimedApply(v)
      [] op = "timed-intent" -> TimedIntent
      [] op = "probe-confirm" -> ProbeConfirmation
      [] op = "timed-confirm" -> TimedConfirmation
      [] OTHER ->
           /\ CASE op \in {"store","offer","report"} -> Link(s.leader,v)
                 [] op = "receive" -> Link(v,s.leader)
                 [] OTHER -> TRUE
           /\ IF op = "offer" THEN Offer(v) ELSE Scheduled(action)
           /\ UNCHANGED t

AdvanceSchedule ==
    /\ step < Len(TurnoverSchedule)
    /\ LET action == TurnoverSchedule[step+1] IN
       \/ /\ TurnoverAction(action) /\ step' = step+1
       \/ /\ action[1] = "timed-intent" /\ ~WaitReady
          /\ \E dh,dc \in A..B: TimedTick(dh,dc)
          /\ UNCHANGED step

OriginalDeadline ==
    LET deadlines == {D} \cup {t.grants[i].heartbeat.send+D : i \in t.accepted}
    IN s.deadline = (CHOOSE deadline \in deadlines:
                       \A other \in deadlines: deadline >= other)

GrantRequestExact ==
    t.delivery.accepted => t.grants[t.delivery.grant].heartbeat.nonce = t.delivery.nonce

FreshRequiresContact ==
    /\ Len(t.grants) <= 2
    /\ \A i \in DOMAIN t.grants:
           /\ t.grants[i].heartbeat.nonce = t.grants[i].round.nonce
           /\ MajorityOf(t.grants[i].round.matches,Voters)

(* Absolute local samples audit the two capped ages independently.
   No further leader installation or grant application at voter 3 is
   scheduled after the final barrier. *)
InstallationWait ==
    \A at \in {t.intentAt,t.confirmedAt} \ {NoSend}: at-t.installedAt >= Wait

LocalCutoffWait ==
    \A at \in {t.intentAt,t.confirmedAt} \ {NoSend}: at-t.cutoffAt[FinalLeader] >= Wait

TurnoverRecorded ==
    /\ s.term = 3 /\ s.terms[OldLeader] = 1 /\ s.leader = FinalLeader
    /\ Link(OldLeader,FinalLeader) /\ ~Link(FinalLeader,OldLeader)
    /\ t.cutoffAt[FinalLeader] > t.cutoffAt[OldLeader]
    /\ s.renewedLate /\ t.accepted = {1,2} /\ Len(t.grants) = 2
    /\ t.heartbeat.receiver = OldLeader /\ t.round.nonce = 3
    /\ t.round.matches = {OldLeader} /\ t.delivery.nonce = 3
    /\ t.fresh = "refused" /\ ~t.delivery.accepted
    /\ s.applied[FinalLeader] = LossIndex /\ s.applied[2] = LossIndex
    /\ s.chosen[SecondRenewal].kind = "renewal"
    /\ s.chosen[IntentIndex].kind = "intent"
    /\ s.records[FinalLeader] = {s.chosen} /\ s.records[2] = {s.chosen}
    /\ s.pins[FinalLeader] = {} /\ s.pins[2] = {}

(* Each of the four schedules has three initial ticks and can need all
   twelve remaining ticks at the slow controller rate. With deadlock
   checking enabled, allow a self-loop only at the intended endpoint. *)
TurnoverNext ==
    \/ AdvanceSchedule
    \/ /\ step = Len(TurnoverSchedule) /\ TurnoverRecorded
       /\ UNCHANGED turnoverVars

TurnoverSpec == TurnoverInit /\ [][TurnoverNext]_turnoverVars

NoInstallationBoundTurnover ==
    ~(TurnoverRecorded /\ t.cutoffAt[FinalLeader] < t.installedAt)

NoCutoffBoundTurnover ==
    ~(TurnoverRecorded /\ t.cutoffAt[FinalLeader] > t.installedAt)
=============================================================================
