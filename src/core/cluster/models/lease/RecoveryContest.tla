--------------------------- MODULE RecoveryContest ---------------------------
EXTENDS Integers, FiniteSets
CONSTANT Mutation
VARIABLE s

(* Both candidates have the same authenticated manifest except for the
   candidate identity. The other two old voters are durably fenced. *)
Survivors == {1,2}
NoPledge == 0
NoAnchor == -1
Tail == 2
Packet(kind,from,to) == [kind |-> kind, from |-> from, to |-> to]

Init ==
    s = [up |-> Survivors, stopped |-> {}, pledge |-> [v \in Survivors |-> NoPledge],
         packets |-> {}, selfProofs |-> [v \in Survivors |-> {}],
         receipts |-> [v \in Survivors |-> {}], age |-> [v \in Survivors |-> NoAnchor],
         oldTail |-> Tail, seeded |-> {}, booted |-> {}, running |-> {},
         raced |-> FALSE, dropped |-> FALSE, restarted |-> FALSE]

Self(v) == s.pledge[v] = v
ReadyToRecover(v) ==
    Self(v) /\ (s.receipts[v] = Survivors \ {v} \/ Mutation = "missing-receipt")

Shutdown(v) ==
    /\ v \in s.up \ s.stopped
    /\ s' = [s EXCEPT !.stopped = @ \cup {v}]

(* The stopped store, pledge and its immutable frontier form the boundary
   before any receipt can be sent. A crash before it leaves no receipt. *)
Pledge(v,c) ==
    /\ v \in s.up \cap s.stopped /\ s.pledge[v] = NoPledge
    /\ v = c \/ c \in s.selfProofs[v]
    /\ s' = [s EXCEPT !.pledge[v] = c, !.raced = @ \/ (v = c /\ \E w \in Survivors \ {v}: Self(w))]

Convert(v,c) ==
    /\ v \in s.up /\ Self(v) /\ c # v
    /\ c < v \/ Mutation = "convert-both-directions"
    /\ c \in s.selfProofs[v] \/ Mutation = "convert-without-self-proof"
    /\ s.receipts[v] = {} \/ Mutation = "convert-after-receipt"
    /\ v \notin s.seeded
    /\ s' = [s EXCEPT !.pledge[v] = c, !.age[v] = NoAnchor]

Send(v,c) ==
    /\ v \in s.up /\ v # c
    /\ LET messages ==
          (IF Self(v) THEN {Packet("self-proof",v,c)} ELSE {}) \cup
          (IF s.pledge[v] = c THEN {Packet("surrender",v,c)} ELSE {})
       IN \E m \in messages \ s.packets:
           s' = [s EXCEPT !.packets = @ \cup {m}]

Drop(m) ==
    s' = [s EXCEPT !.packets = @ \ {m}, !.dropped = @ \/ m.kind = "surrender"]

Receive(m) ==
    /\ m.to \in s.up
    /\ LET v == m.to IN
        s' = [s EXCEPT !.packets = @ \ {m},
                      !.selfProofs[v] = IF m.kind = "self-proof" THEN @ \cup {m.from} ELSE @,
                      !.receipts[v] = IF m.kind = "surrender" /\ Self(v) THEN @ \cup {m.from} ELSE @]

Crash(v) ==
    /\ v \in s.up
    /\ s' = [s EXCEPT !.up = @ \ {v},
                      !.pledge[v] = IF Mutation = "forget-pledge" THEN NoPledge ELSE @,
                      !.age[v] = IF v \notin s.seeded THEN NoAnchor ELSE @]

Restart(v) ==
    /\ v \notin s.up
    /\ s' = [s EXCEPT !.up = @ \cup {v},
                      !.stopped = IF s.pledge[v] = NoPledge THEN @ \ {v} ELSE @,
                      !.restarted = @ \/ s.pledge[v] \notin {NoPledge,v}]

OldSigners == {v \in s.up \ s.stopped: s.pledge[v] = NoPledge}
ExtendOld ==
    /\ OldSigners = Survivors
    /\ s.oldTail = 1
    /\ s' = [s EXCEPT !.oldTail = Tail]

Anchor(v) ==
    /\ v \in s.up /\ ReadyToRecover(v) /\ s.age[v] = NoAnchor
    /\ s' = [s EXCEPT !.age[v] = 0]

Tick ==
    s' = [s EXCEPT !.oldTail = IF @ > 0 THEN @ - 1 ELSE @,
                   !.age = [v \in Survivors |-> LET age == s.age[v] IN
                        IF v \in s.up /\ age \in 0..(Tail - 1) THEN age + 1 ELSE age]]

Seed(v) ==
    /\ v \in s.up /\ ReadyToRecover(v) /\ v \notin s.seeded
    /\ s.age[v] = Tail \/ Mutation = "skip-drain"
    /\ s' = [s EXCEPT !.seeded = @ \cup {v}]

Publish(v) ==
    /\ v \in s.seeded \cap s.up /\ v \notin s.booted
    /\ s' = [s EXCEPT !.booted = @ \cup {v}]

Start(v) ==
    /\ v \in s.booted \cap s.up
    /\ LET execution == IF <<1,<<v,1>>>> \in s.running THEN <<1,<<v,2>>>> ELSE <<1,<<v,1>>>>
       IN /\ execution \notin s.running
          /\ execution[2][2] = 1 \/ Mutation = "duplicate-start"
          /\ s' = [s EXCEPT !.running = @ \cup {execution}]

Next ==
    \/ \E v \in Survivors:
            Shutdown(v) \/ Crash(v) \/ Restart(v) \/ Anchor(v) \/ Seed(v) \/ Publish(v) \/ Start(v)
            \/ \E c \in Survivors: Pledge(v,c) \/ Convert(v,c) \/ Send(v,c)
    \/ \E m \in s.packets: Drop(m) \/ Receive(m)
    \/ ExtendOld \/ Tick
Spec == Init /\ [][Next]_s

SingleRecovery == Cardinality(s.seeded) <= 1
NoPrematureSeed == s.seeded # {} => s.oldTail = 0
SurrenderFences == \A v \in Survivors: s.pledge[v] # NoPledge => v \in s.stopped
Physical == (IF s.oldTail > 0 THEN {<<1,<<0,0>>>>} ELSE {}) \cup s.running
SingleExecution == Cardinality(Physical) <= 1

(* If everyone has surrendered and nobody retains a self-pledge, no
   continuation can seed. Retransmission and reboot preserve that impasse. *)
RecoveryRemainsPossible ==
    (\A v \in Survivors: s.pledge[v] # NoPledge) => \E v \in Survivors: Self(v)
NoContestWinner ==
    ~(s.raced /\ s.dropped /\ s.restarted /\ Cardinality(s.booted) = 1)
=============================================================================
