---------------------------- MODULE MaintenanceWire ---------------------------
(* Maintenance offer, acknowledgement, activation, installation and
   confirmation over a lossy, delaying, reordering and duplicating wire,
   with one leader handover and one follower restart.

   This composes only the agreed semantics in the store and supervisor
   at HEAD (replication/maintenance.rs, record/maintenance.rs, the
   supervisor's maintenance event) and D118:
   - a committed offer is inert, a new committed offer replaces the one
     pending offer slot, and an acknowledgement binds the exact offer
     position, never the leader that collects it;
   - the leader collects acknowledgements in memory for the current
     offer only, and loses them on handover;
   - activation is a separate log entry, applied only for the current,
     unactivated offer and not after a committed loss; once committed it
     is durable, outlives a successor offer and any later leader;
   - a supervisor prepares a later offer over an earlier preparation,
     refuses an earlier one, refuses preparation once maintenance is
     installed, and installs only the exact offer it prepared while its
     execution is live, with the deadline anchored at its original
     request sample;
   - every replica holds an applied activation from its own apply time
     for the full maintenance duration plus the stop tail; a restarted
     replica charges a fresh full wait, and a new leader applies every
     committed entry under its own term before a loss;
   - a planned shutdown needs a confirmation of the exact installation
     from every named host, aged on the controller clock and charged
     with the delivery bound.

   Clocks run at one shared unit rate. Drift and wake error are checked
   separately in MaintenanceRaftTiming. The confirmation delivery bound
   Delay is an explicit assumption, not a proven property: the
   environment never delivers a confirmation older than Delay, and
   `unbounded-delay` shows the shutdown check depends on it. Raft is
   abstracted to one log whose leader-originated entries commit
   atomically, except one activation that may be pending at handover. *)
EXTENDS Integers
CONSTANT Mutation
VARIABLE s

Hosts == {1,2}
Offers == 1..2
Ordinary == 2
M == 4
Tail == 1
Outage == 1
Delay == 1
Horizon == 6
\* Each host's original maintenance request is sampled before any offer.
Request == 0
Max(a,b) == IF a >= b THEN a ELSE b

Init ==
    s = [now |-> 0, leader |-> "a", handedOver |-> FALSE, barrier |-> TRUE,
         offers |-> 0, pending |-> 0, acts |-> {}, inherited |-> FALSE,
         applied |-> [c \in {"a","b"} |-> {}], hold |-> [c \in {"a","b"} |-> 0],
         restarted |-> FALSE, lost |-> FALSE, loser |-> "none",
         prep |-> [h \in Hosts |-> 0], everPrep |-> [h \in Hosts |-> {}],
         installed |-> [h \in Hosts |-> 0], deadline |-> [h \in Hosts |-> Ordinary],
         ackMsg |-> {}, coll |-> {},
         confMsg |-> [h \in Hosts |-> -1], conf |-> [h \in Hosts |-> -1],
         planned |-> 0, planner |-> "none"]

Ctl == s.leader \in {"a","b"}
Open == Ctl /\ s.barrier /\ s.pending = 0 /\ ~s.lost /\ s.planned = 0
\* The store's apply-time check for an activation of offer k.
Accept(k) == k = s.offers /\ k \notin s.acts /\ ~s.lost
LastAct == IF 2 \in s.acts THEN 2 ELSE 1

Tick ==
    /\ s.now < Horizon
    /\ s' = [s EXCEPT !.now = @ + 1,
          !.conf = [h \in Hosts |->
              IF Mutation = "unaged-confirmation" \/ @[h] <= 0 THEN @[h] ELSE @[h] - 1]]

(* Controller. *)
CommitOffer ==
    /\ Open /\ s.offers < 2
    /\ s' = [s EXCEPT !.offers = @ + 1, !.coll = {}]
ReceiveAck(h) ==
    /\ Ctl /\ s.planned = 0 /\ s.offers > 0 /\ h \notin s.coll
    /\ \/ <<h, s.offers>> \in s.ackMsg
       \/ Mutation = "any-offer-ack" /\ \E k \in Offers: <<h, k>> \in s.ackMsg
    /\ s' = [s EXCEPT !.coll = @ \cup {h}]
ProposeActivation ==
    /\ Open /\ s.offers > 0 /\ s.offers \notin s.acts
    /\ (s.coll = Hosts \/ (Mutation = "partial-ack" /\ s.coll # {}))
    /\ s' = [s EXCEPT !.pending = s.offers]
CommitActivation ==
    /\ Ctl /\ s.barrier /\ s.pending # 0 /\ s.planned = 0
    /\ IF Accept(s.pending)
       THEN s' = [s EXCEPT !.acts = @ \cup {s.pending}, !.pending = 0,
                 !.applied[s.leader] = @ \cup {s.pending},
                 !.hold[s.leader] = Max(@, s.now + M),
                 !.conf = [h \in Hosts |-> -1]]
       ELSE s' = [s EXCEPT !.pending = 0]
(* The follower applies committed activations at its own pace. *)
ApplyFollower ==
    /\ s.leader # "b" /\ s.applied.b # s.acts
    /\ s' = [s EXCEPT !.applied.b = s.acts,
          !.hold.b = IF Mutation = "forget-follower-hold" THEN @ ELSE Max(@, s.now + M)]
(* The applied activations are durable; the volatile hold timer is not,
   so a restarted replica charges a fresh full wait from its restart. *)
RestartFollower ==
    /\ s.leader # "b" /\ ~s.restarted /\ s.applied.b # {}
    /\ s' = [s EXCEPT !.restarted = TRUE,
          !.hold.b = IF Mutation = "restart-forgets-hold" THEN 0 ELSE s.now + M]
(* The leader of term 1 stops. Its in-memory collections are gone, and
   its uncommitted activation is either overwritten or in the log the
   new leader inherits. *)
Handover ==
    /\ s.leader = "a" /\ ~s.handedOver /\ s.planned = 0
    /\ \E keep \in BOOLEAN:
         s' = [s EXCEPT !.leader = "b", !.handedOver = TRUE, !.barrier = FALSE,
               !.coll = {}, !.conf = [h \in Hosts |-> -1],
               !.pending = IF keep THEN @ ELSE 0]
(* The new leader commits an entry in its own term, which commits an
   inherited activation, and applies every committed entry. *)
Barrier ==
    /\ s.leader = "b" /\ ~s.barrier
    /\ LET acts == IF s.pending # 0 /\ Accept(s.pending) THEN s.acts \cup {s.pending} ELSE s.acts
       IN s' = [s EXCEPT !.barrier = TRUE, !.pending = 0, !.acts = acts,
                 !.inherited = @ \/ acts # s.acts,
                 !.applied.b = acts,
                 !.hold.b = IF s.applied.b # acts THEN Max(@, s.now + M) ELSE @]
Lose ==
    /\ Ctl /\ ~s.lost /\ s.planned = 0 /\ s.pending = 0
    /\ (s.barrier \/ Mutation = "skip-barrier")
    /\ s.now >= Ordinary + Tail
    /\ s.now >= s.hold[s.leader] + Tail
    /\ s' = [s EXCEPT !.lost = TRUE, !.loser = s.leader]
DeliverConfirmation(h) ==
    /\ Ctl /\ s.planned = 0 /\ s.confMsg[h] >= 0
    \* A confirmation counts only for the latest committed activation.
    /\ s.acts # {} /\ s.installed[h] = LastAct
    /\ (s.now - s.confMsg[h] <= Delay \/ Mutation = "unbounded-delay")
    /\ s' = [s EXCEPT !.conf[h] = (s.deadline[h] - s.confMsg[h])
                 - (IF Mutation = "uncharged-delay" THEN 0 ELSE Delay)]
Plan ==
    /\ Open /\ s.acts # {} /\ s.applied[s.leader] = s.acts
    /\ \/ \A h \in Hosts: s.conf[h] > Outage
       \/ Mutation = "missing-confirmation" /\ \E h \in Hosts: s.conf[h] > Outage
    /\ s' = [s EXCEPT !.planned = s.now + Outage, !.planner = s.leader, !.leader = "none"]

(* Supervisors. Offers and activations are readable once committed, in
   any order and any number of times. *)
Prepare(h, k) ==
    /\ k <= s.offers /\ s.prep[h] < k /\ s.installed[h] = 0 /\ s.now < s.deadline[h]
    /\ s' = [s EXCEPT !.prep[h] = k, !.everPrep[h] = @ \cup {k},
          !.deadline[h] = IF Mutation = "install-on-prepare" THEN Request + M ELSE @]
SendAck(h) ==
    /\ s.prep[h] # 0
    /\ s' = [s EXCEPT !.ackMsg = @ \cup {<<h, s.prep[h]>>}]
Install(h) ==
    /\ s.installed[h] = 0 /\ s.now < s.deadline[h] /\ s.prep[h] # 0
    /\ \/ s.prep[h] \in s.acts
       \/ Mutation = "install-any-prepared" /\ s.acts # {}
    /\ s' = [s EXCEPT !.installed[h] = s.prep[h],
          !.deadline[h] = IF Mutation = "install-time-anchor" THEN s.now + M ELSE Request + M]
Confirm(h) ==
    /\ s.installed[h] # 0 /\ s.now < s.deadline[h]
    /\ s' = [s EXCEPT !.confMsg[h] = s.now]

Next ==
    \/ Tick \/ CommitOffer \/ ProposeActivation \/ CommitActivation \/ ApplyFollower
    \/ RestartFollower \/ Handover \/ Barrier \/ Lose \/ Plan
    \/ \E h \in Hosts: ReceiveAck(h) \/ DeliverConfirmation(h) \/ SendAck(h)
                       \/ Install(h) \/ Confirm(h) \/ \E k \in Offers: Prepare(h, k)
Spec == Init /\ [][Next]_s

(* Item 10 under D118: no lease changes without a committed activation
   of the offer the host installed. *)
LeaseUnchanged == \A h \in Hosts: s.deadline[h] # Ordinary => s.installed[h] \in s.acts
(* D118: every committed activation follows every named host's durable
   preparation of that exact offer. *)
ActivationAcknowledged == \A k \in s.acts: \A h \in Hosts: k \in s.everPrep[h]
ExactInstallation ==
    \A h \in Hosts: s.installed[h] # 0 =>
        s.installed[h] \in s.acts /\ \A g \in Hosts: s.installed[h] \in s.everPrep[g]
Guarantee == s.lost => \A h \in Hosts: s.now >= s.deadline[h] + Tail
SafePlannedShutdown ==
    s.planned > 0 => \A h \in Hosts: s.installed[h] # 0 /\ s.deadline[h] > s.planned

(* Witness targets, each expected to be violated. *)
NoInheritedActivation == ~(s.inherited /\ \A h \in Hosts: s.installed[h] # 0)
NoReplacedActivation == ~(2 \in s.acts /\ \A h \in Hosts: <<h, 1>> \in s.ackMsg)
NoSplitInstall ==
    ~(\E h, g \in Hosts: s.installed[h] = 1 /\ s.installed[g] = 0 /\ s.prep[g] = 2)
NoPlannedShutdown == s.planned = 0
NoPlannedAfterHandover == ~(s.planned > 0 /\ s.planner = "b")
NoLossAfterMaintenance == ~(s.lost /\ \A h \in Hosts: s.installed[h] # 0)
NoRestartedHoldLoss == ~(s.restarted /\ s.loser = "b" /\ \A h \in Hosts: s.installed[h] # 0)
=============================================================================
