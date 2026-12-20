--------------------------- MODULE MaintenanceFreeze ---------------------------
(* A PROPOSED guard, not installed behaviour: a committed freeze of
   protected execution admission that holds from a planned-shutdown
   clearance until the stop, and ends only with a deliberate committed
   release. Nothing in the store, daemon or supervisor implements it.

   The store gate at HEAD (replication/planned_shutdown.rs, decide())
   checks the exact applied set of live protected executions against the
   activated offer and refuses while a committed permit is still in
   flight. That check holds at one controller sample. The stop itself is
   a later, outside act: the operator or tool that received the clearance
   powers the control node off. Nothing at HEAD stops the leader from
   appending, committing and binding a new protected permit in between,
   and such an execution has only ordinary authority, which cannot be
   renewed while the control role is down. `no-freeze` keeps the HEAD
   checks and fails `SafePlannedShutdown`.

   The guard modelled here:
   - the leader appends a freeze entry before clearance; a permit entry
     that applies after a committed freeze in the log is refused at
     apply, whatever its append-time check saw;
   - clearance requires the freeze committed and applied, with no
     release entry anywhere in the leader's log, and keeps the HEAD
     exact-set and in-flight checks;
   - the freeze is replicated state: a controller restart or a leader
     handover keeps it; only a committed release entry ends it, and
     there is no timeout;
   - a release is appended only when no clearance is outstanding: the
     holder gave its clearance up, or the stop consumed it and the
     control role has returned. Who issues a release is not decided.

   Abstractions. `Covered` is the set the activated offer names, whose
   confirmed maintenance deadlines cover the stop tail and the outage for
   a stop within the clearance margin; that timing is checked in
   MaintenanceWire and by the gate's usable interval, not here. An
   uncovered execution has only an ordinary deadline shorter than the
   outage. "a" and "b" are successive leaderships of the control role;
   the planned stop takes the whole control role down, as for the single
   control node of phase 1 item 10. Raft is one log whose uncommitted
   suffix a handover may truncate to any prefix; commit applies the head
   entry. Binding a committed permit into the lease inventory needs the
   control role and is one atomic step. No clocks, hosts, offers,
   acknowledgements or confirmations. *)
EXTENDS Integers, Sequences
CONSTANT Mutation
VARIABLE s

Execs == 1..3
Covered == {1}
MaxLog == 3
MaxFreezes == 2

Init ==
    s = [leader |-> "a", handedOver |-> FALSE, restarted |-> FALSE,
         log |-> <<>>, permits |-> {}, live |-> Covered, appended |-> Covered,
         frozen |-> FALSE, volatile |-> FALSE, freezes |-> 0,
         refused |-> FALSE, cleared |-> FALSE, afterClear |-> {},
         down |-> FALSE, returned |-> FALSE]

Ctl == s.leader \in {"a","b"}
Pending(k) == \E i \in 1..Len(s.log): s.log[i].k = k
\* The freeze the leader checks against. `volatile-freeze` keeps it only
\* in the leader's memory.
Holds == IF Mutation = "volatile-freeze" THEN s.volatile ELSE s.frozen
Note(x) == IF s.cleared THEN s.afterClear \cup {x} ELSE s.afterClear

(* A protected placement. The leader refuses to append one while its
   applied freeze holds. *)
AppendPermit(e) ==
    /\ Ctl /\ e \notin s.appended /\ Len(s.log) < MaxLog /\ ~Holds
    /\ s' = [s EXCEPT !.log = Append(@, [k |-> "permit", e |-> e]),
                      !.appended = @ \cup {e}]
AppendFreeze ==
    /\ Ctl /\ Mutation # "no-freeze" /\ s.freezes < MaxFreezes
    /\ IF Mutation = "volatile-freeze"
       THEN ~s.volatile /\ s' = [s EXCEPT !.volatile = TRUE, !.freezes = @ + 1]
       ELSE /\ ~s.frozen /\ ~Pending("freeze") /\ Len(s.log) < MaxLog
            /\ s' = [s EXCEPT !.log = Append(@, [k |-> "freeze", e |-> 0]),
                              !.freezes = @ + 1]
(* A deliberate release, never a timeout. *)
AppendRelease ==
    /\ Ctl /\ (~s.cleared \/ Mutation = "release-while-cleared")
    /\ IF Mutation = "volatile-freeze"
       THEN s.volatile /\ s' = [s EXCEPT !.volatile = FALSE]
       ELSE /\ s.frozen /\ ~Pending("release") /\ Len(s.log) < MaxLog
            /\ s' = [s EXCEPT !.log = Append(@, [k |-> "release", e |-> 0])]
(* Commit and apply the head entry. A permit after a committed freeze is
   refused at apply. *)
Commit ==
    /\ Ctl /\ s.log # <<>>
    /\ LET x == Head(s.log)
           admit == x.k = "permit" /\ (Mutation = "append-time-only" \/ ~Holds)
       IN s' = [s EXCEPT !.log = Tail(@),
                 !.permits = IF admit THEN @ \cup {x.e} ELSE @,
                 !.refused = @ \/ (x.k = "permit" /\ ~admit),
                 !.afterClear = IF x.k = "permit" /\ ~admit THEN Note("refused") ELSE @,
                 !.frozen = CASE x.k = "freeze" -> TRUE
                              [] x.k = "release" -> FALSE
                              [] OTHER -> @]
(* A committed permit binds a protected execution into the applied lease
   inventory. *)
Bind(e) ==
    /\ Ctl /\ e \in s.permits
    /\ s' = [s EXCEPT !.permits = @ \ {e}, !.live = @ \cup {e}]

(* decide(): the exact applied set equals the offer's, no committed permit
   is in flight, and the freeze is committed with no release in the log. *)
Clear ==
    /\ Ctl /\ ~s.cleared /\ ~s.returned
    /\ s.live = Covered /\ s.permits = {}
    /\ CASE Mutation = "no-freeze" -> TRUE
         [] Mutation = "volatile-freeze" -> s.volatile
         [] Mutation = "uncommitted-freeze" ->
                (s.frozen \/ Pending("freeze")) /\ ~Pending("release")
         [] Mutation = "ignore-pending-release" -> s.frozen
         [] OTHER -> s.frozen /\ ~Pending("release")
    /\ s' = [s EXCEPT !.cleared = TRUE, !.afterClear = {}]
(* The holder gives the clearance up without stopping. *)
Abandon ==
    /\ s.cleared /\ ~s.down
    /\ s' = [s EXCEPT !.cleared = FALSE]
(* The outside stop, at any later moment, whatever the controller did
   since the clearance. *)
Shutdown ==
    /\ s.cleared /\ ~s.down /\ ~s.returned
    /\ s' = [s EXCEPT !.down = TRUE, !.cleared = FALSE, !.leader = "none",
                      !.volatile = FALSE]
Return ==
    /\ s.down
    /\ s' = [s EXCEPT !.down = FALSE, !.returned = TRUE,
                      !.leader = IF s.handedOver THEN "b" ELSE "a"]

(* The controller restarts: its log and applied state are durable, its
   memory is not. *)
Restart ==
    /\ Ctl /\ ~s.restarted
    /\ s' = [s EXCEPT !.restarted = TRUE, !.volatile = FALSE,
                      !.afterClear = Note("restart")]
(* A new leader keeps any prefix of the uncommitted suffix. *)
Handover ==
    /\ s.leader = "a" /\ ~s.handedOver
    /\ \E n \in 0..Len(s.log):
         s' = [s EXCEPT !.leader = "b", !.handedOver = TRUE, !.volatile = FALSE,
                        !.log = SubSeq(@, 1, n), !.afterClear = Note("handover")]

Next ==
    \/ AppendFreeze \/ AppendRelease \/ Commit \/ Clear \/ Abandon
    \/ Shutdown \/ Return \/ Restart \/ Handover
    \/ \E e \in Execs: AppendPermit(e) \/ Bind(e)
Spec == Init /\ [][Next]_s

(* Item 10: while the control role is down for a planned outage, every
   live protected execution is one whose confirmed maintenance deadline
   covers the outage, so no supervisor stops it. *)
SafePlannedShutdown == s.down => s.live \subseteq Covered
(* An outstanding clearance stays exact until it is used or given up. *)
ClearanceStable == s.cleared => s.live = Covered /\ s.permits = {}

(* Witness targets, each expected to be violated. *)
NoPlannedShutdown == ~s.down
NoShutdownAfterHandover == ~(s.down /\ "handover" \in s.afterClear)
NoShutdownAfterRestart == ~(s.down /\ "restart" \in s.afterClear)
NoRefusedRace == ~(s.down /\ "refused" \in s.afterClear)
NoAdmissionAheadOfFreeze == ~(s.frozen /\ ~(s.live \subseteq Covered))
NoAdmissionAfterRelease == ~(s.returned /\ ~(s.live \subseteq Covered))
=============================================================================
