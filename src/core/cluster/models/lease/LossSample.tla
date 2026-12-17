------------------------------ MODULE LossSample -----------------------------
EXTENDS Integers, LeaseClock
CONSTANT Mutation
VARIABLE s

(* A leader samples authority before entering the serialized append path.
   One intervening change is enough to test each binding independently.
   Epoch, roster, incarnation and the two protected runs are fixed. The
   third, unprotected run is deliberately still live at application. *)
Protected == {1,2}
Runs == Protected \cup {3}
Duration(i) == IF i = 1 THEN 1 ELSE 2
Wait(i) == DrainBound(Duration(i),1,1,1,2,1)
Cap(i,n) == IF n > Wait(i) THEN Wait(i) ELSE n
Zero == [i \in Protected |-> 0]
Basis == {"origin","continuity","revision","term","predecessor"}
Token == [k \in Basis |-> 0]
OnlyHost == s.role = "host"
FirstPhase == s.intent.position = 0

(* The controller is installed at the start of the interval. Each run's
   last grant may be old or just applied. Real time to physical stop is an
   upper bound at the slow rate, including initiation and forced stop.
   Inherited authority may still be live despite an old local cut-off. *)
Init ==
    \E recent \in SUBSET Protected, inherited \in SUBSET Protected,
       inventory \in {Runs, Runs \ {2}},
       role \in {"host","promoting","voter"}:
        s = [phase |-> "open", role |-> role, proposedAs |-> "none", known |-> inventory,
             current |-> Token, sample |-> Token, sampled |-> FALSE, changed |-> FALSE,
             intent |-> [position |-> 0, term |-> 0, revision |-> 0, operation |-> 0],
             operation |-> 0,
             installed |-> 0, jumped |-> FALSE,
             age |-> [i \in Protected |-> IF i \in recent THEN 0 ELSE Wait(i)],
             left |-> [i \in Runs |-> IF i = 3 THEN 1
                      ELSE IF i \in recent \cup inherited THEN Duration(i)+2 ELSE 0]]

Advance(delta,real) ==
    /\ s.phase = "open"
    /\ s' = [s EXCEPT !.installed = Cap(2,@+delta),
            !.age = [i \in Protected |-> Cap(i,s.age[i]+delta)],
            !.left = [i \in Runs |-> IF i = 3 THEN s.left[i]
                      ELSE Remaining(s.left[i],real)],
            !.jumped = @ \/ real = 0]
Tick == \E dc \in 1..2: Advance(dc,1)
Wake == ~s.jumped /\ Advance(1,0)

Sample ==
    /\ s.phase = "open" /\ OnlyHost
    /\ (Mutation = "partial-inventory" \/ Protected \subseteq s.known)
    /\ \A i \in Protected \cap s.known:
           (Mutation = "first-run" /\ i = 2) \/
           ((Mutation = "skip-install" \/ s.installed >= Wait(i)) /\
            (Mutation = "old-cutoff" \/ s.age[i] >= Wait(i)))
    /\ s' = [s EXCEPT !.sample = s.current, !.sampled = TRUE]

(* A new cut-off revision alone resets run 2 without a new log entry.
   Conservatively restart its physical upper bound as well.
   Loss of continuity invalidates elapsed time even on the same origin.
   The applied predecessor can also advance without a new grant. *)
Change(k) ==
    /\ s.phase = "open" /\ s.sampled /\ ~s.changed
    /\ LET reset == k \in {"origin","continuity"} IN
        s' = [s EXCEPT !.current[k] = @+1, !.changed = TRUE,
              !.installed = IF reset \/ k = "term" THEN 0 ELSE @,
              !.age = IF reset THEN Zero ELSE IF k = "revision"
                      THEN [s.age EXCEPT ![2] = 0] ELSE @,
              !.left = IF k = "revision" THEN [s.left EXCEPT ![2] = Duration(2)+2] ELSE @,
              !.jumped = IF reset THEN FALSE ELSE @]

AppendLoss ==
    /\ s.phase = "open" /\ s.sampled
    /\ (OnlyHost \/ Mutation = "skip-proposal-role")
    /\ \A k \in Basis: Mutation = k \/ s.sample[k] = s.current[k]
    /\ \E operation \in {1,2}:
        /\ FirstPhase \/
           /\ (Mutation = "changed-operation" \/ s.intent.operation = operation)
           /\ (Mutation = "changed-term" \/ s.intent.term = s.current["term"])
           /\ (Mutation = "displaced-intent" \/ s.intent.position = s.current["predecessor"])
        /\ s' = [s EXCEPT !.phase = IF FirstPhase THEN "intent" ELSE "pending",
                          !.proposedAs = s.role, !.operation = operation]

(* Application of the committed intent changes the predecessor but has
   no domain effect. Confirmation needs its own sample. Only one operation
   can be pending. A superseded intent cannot produce a confirmation. *)
ApplyIntent ==
    /\ s.phase = "intent"
    /\ s' = [s EXCEPT !.phase = "open", !.sampled = FALSE,
                      !.current["predecessor"] = @+1,
                      !.intent = [position |-> s.current["predecessor"]+1,
                                  term |-> s.current["term"],
                                  revision |-> s.current["revision"],
                                  operation |-> s.operation]]

(* A role change can race either proposal or application. Taking the
   committed position must still advance local apply on refusal. *)
Promote ==
    /\ s.phase \in {"open","pending"} /\ s.sampled /\ OnlyHost
    /\ \E role \in {"promoting","voter"}: s' = [s EXCEPT !.role = role]
Apply ==
    /\ s.phase = "pending"
    /\ s' = [s EXCEPT !.phase = IF OnlyHost \/ Mutation = "skip-role"
                                THEN "recorded" ELSE "refused"]

Next == Tick \/ Wake \/ Sample \/ (\E k \in Basis: Change(k))
        \/ AppendLoss \/ ApplyIntent \/ Promote \/ Apply
Spec == Init /\ [][Next]_s

Stopped == s.phase # "open" => (\A i \in Protected: s.left[i] = 0)
Bound == s.phase # "open" =>
    /\ s.proposedAs = "host"
    /\ s.sample = s.current /\ Protected \subseteq s.known
    /\ \A i \in Protected: s.installed >= Wait(i) /\ s.age[i] >= Wait(i)
    /\ s.phase = "intent" \/
       /\ ~FirstPhase
       /\ s.intent.position = s.current["predecessor"]
       /\ s.intent.term = s.current["term"]
       /\ s.intent.operation = s.operation
Eligible == s.phase \in {"recorded","refused"} => ((s.phase = "recorded") = OnlyHost)
NoFreshRetry == ~(s.phase = "recorded" /\ s.intent.revision = 0 /\
                  s.current["revision"] = 1 /\ s.left[3] = 1)
NoRefusal == ~(s.phase = "refused" /\ s.role = "promoting")
=============================================================================
