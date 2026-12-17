-------------------------- MODULE TwoVoterPromises --------------------------
EXTENDS Naturals, Integers, FiniteSets, Sequences
CONSTANT Mutation
VARIABLES s, scenario, step
vars == <<s, scenario, step>>

Pair == {1, 2}
Other(x) == 3 - x
Ordinary == 3
Duration == 5
StopTail == 1
Horizon == 10
Leadership == <<1, 1>>  \* One OpenRaft leadership: numeric term and node ID.
Activation == 2
Epoch == 1
Installation == 1
None == [voter |-> 0, target |-> 0, incarnation |-> 0, generation |-> 0,
         installation |-> 0, epoch |-> 0, activation |-> 0,
         boot |-> 0, challenge |-> 0, sent |-> 0]
Max(a, b) == IF a >= b THEN a ELSE b

AtVoter(op, x, v) == <<[op |-> op, x |-> x, voter |-> v]>>
A(op, x) == AtVoter(op, x, x)
T == A("tick", 0)
Send(x) == A("send", x)
Stage(x) == A("stage", x)
Reserve(x) == A("reserve", x)
Emit(x) == A("emit", x)
Receive(x) == A("receive", x)
Offer(x) == Send(x) \o Stage(x)
Reply(x) == Reserve(x) \o Emit(x)
Prepare(x) == Offer(x) \o Reply(x)
Carry(x) == Prepare(x) \o Receive(x)
AttemptLoss(x) == A("commit", x) \o A("replace", x)
RaceLoss == A("pin-home", 1) \o A("pin-peer", 1) \o AttemptLoss(1)

Scenarios ==
    [both |-> T \o Carry(1) \o Carry(2) \o T \o T \o T
                   \o Carry(1) \o Carry(2) \o T \o T \o T \o AttemptLoss(1) \o AttemptLoss(2),
     pinned |-> A("pin-home", 1) \o A("pin-peer", 1) \o T \o Carry(1) \o Carry(2) \o T \o T \o T,
     singlePin |-> A("pin-home", 1) \o T \o Carry(1) \o Carry(2) \o T \o T \o T,
     ordinaryLoss |-> RaceLoss,
     afterLoss |-> T \o Offer(1) \o T \o T \o T \o RaceLoss \o Reply(1) \o Receive(1),
     hold |-> T \o Carry(1) \o T \o T \o T \o RaceLoss \o T \o T \o T \o RaceLoss,
     pinFirst |-> A("pin-home", 1) \o T \o Carry(1) \o T \o T \o T \o RaceLoss,
     reordered |-> T \o Prepare(1) \o T \o Prepare(1)
                        \o Receive(1) \o Receive(1),
     delayed |-> T \o Prepare(1) \o T \o Receive(1),
     oldRequest |-> T \o Prepare(1) \o Send(1) \o Receive(1),
     dropped |-> T \o Prepare(1) \o A("drop", 1) \o Emit(1) \o Receive(1) \o Receive(1),
     late |-> T \o Prepare(1) \o T \o T \o T \o Receive(1) \o T \o T \o Receive(1),
     hostBefore |-> T \o Offer(1) \o A("host-restart", 1) \o Send(1) \o Reply(1) \o Receive(1),
     hostAfter |-> T \o Prepare(1) \o A("host-restart", 1) \o Send(1) \o Receive(1),
     hostClock |-> T \o Prepare(1) \o A("host-clock", 1) \o Receive(1),
     voterBefore |-> T \o Offer(1) \o Emit(1) \o Receive(1)
                          \o A("voter-down", 1) \o A("voter-up", 1)
                          \o Emit(1) \o Receive(1) \o Stage(1) \o Reply(1) \o Receive(1),
     voterAfter |-> T \o Offer(1) \o Reserve(1) \o A("voter-down", 1) \o T \o A("voter-up", 1)
                         \o Stage(1) \o Reply(1) \o Receive(1) \o T \o T \o T \o RaceLoss,
     clock |-> T \o Carry(1) \o T \o T \o T \o A("clock-break", 1) \o RaceLoss
                    \o A("clock-read", 1) \o T \o T \o T \o RaceLoss \o T \o T \o T \o RaceLoss,
     unknownClock |-> T \o Offer(1) \o A("clock-break", 1) \o Reply(1) \o Receive(1),
     fresh |-> A("contact", 1) \o T \o Carry(1) \o T \o Carry(1),
     peerHold |-> Offer(1) \o Reserve(1) \o T
                       \o AtVoter("stage", 1, 2) \o Reply(2) \o Receive(1)
                       \o T \o T \o T \o T \o T \o RaceLoss \o T \o RaceLoss,
     sharedVoter |-> Offer(1) \o Reserve(1) \o T \o T \o Send(2) \o AtVoter("stage", 2, 1)
                          \o Reply(1) \o Receive(2) \o A("pin-home", 1)
                          \o T \o T \o T \o T \o A("pin-home", 1),
     restartPin |-> A("pin-home", 1) \o A("pin-peer", 1)
                         \o A("voter-down", 1) \o A("voter-up", 1) \o T \o Carry(1)
                         \o T \o T \o T \o AttemptLoss(1),
     binding |-> T \o Send(1) \o A("cached", 1) \o Receive(1)]

Init ==
    /\ scenario \in DOMAIN Scenarios /\ step = 0
    /\ s = [now |-> 0, split |-> FALSE, cuts |-> 0, splitSince |-> Horizon+1,
            healedAt |-> -1, cutWithBothHolds |-> FALSE,
            up |-> Pair, unknown |-> {}, fresh |-> [v \in Pair |-> 0],
            boot |-> [x \in Pair |-> 1], serial |-> [x \in Pair |-> 0],
            request |-> [x \in Pair |-> None], pending |-> [v \in Pair |-> None],
            saved |-> {}, mail |-> {},
            hold |-> [v \in Pair |-> [x \in Pair |-> 0]],
            owed |-> [v \in Pair |-> [x \in Pair |-> 0]],
            due |-> [x \in Pair |-> Ordinary], authorised |-> [x \in Pair |-> Ordinary],
            executing |-> Pair, stopped |-> {}, tailUntil |-> [x \in Pair |-> 0],
            pins |-> {}, acknowledgements |-> {}, lost |-> {}, lossAt |-> [x \in Pair |-> -1],
            replacements |-> {}, lossWhileHeld |-> FALSE, deferredByHold |-> {},
            carried |-> [x \in Pair |-> 0], seen |-> {}, last |-> [x \in Pair |-> None],
            reordered |-> FALSE, repeated |-> FALSE, observedLate |-> FALSE,
            retried |-> FALSE]

Tick ==
    LET late == IF Mutation = "late-stop" THEN 1 ELSE 0
        ending == {x \in s.executing: s.due[x] + late = s.now + 1} IN
    /\ s.now < Horizon
    /\ s' = [s EXCEPT !.now = @ + 1, !.executing = @ \ ending, !.stopped = @ \cup ending,
                     !.tailUntil = [x \in Pair |-> IF x \in ending THEN s.now + 1 + StopTail ELSE @[x]]]

(* Up to two network changes interleave at any step, even between reservation
   and reply. Each host can reach its own voter whenever both are available. *)
Toggle ==
    /\ s.cuts < 2
    /\ s' = [s EXCEPT !.split = ~@, !.cuts = @ + 1,
                     !.splitSince = IF s.split THEN Horizon+1 ELSE s.now,
                     !.healedAt = IF s.split THEN s.now ELSE @,
                     !.cutWithBothHolds = @ \/ (~s.split /\ \A v \in Pair: s.hold[v][1] > s.now)]

Challenge(x) ==
    [voter |-> x, target |-> x, incarnation |-> 2, generation |-> 1,
     installation |-> Installation, epoch |-> Epoch, activation |-> Activation,
     boot |-> s.boot[x], challenge |-> s.serial[x]+1, sent |-> s.now]

Ask(x) ==
    s' = IF x \in s.executing THEN
        [s EXCEPT !.request[x] = Challenge(x), !.serial[x] = @ + 1] ELSE s

StageRequest(v, x) ==
    LET q == s.request[x] IN
    s' = IF v \in s.up /\ (v = x \/ ~s.split)
         THEN [s EXCEPT !.pending[v] = IF q = None THEN None ELSE [q EXCEPT !.voter = v]]
         ELSE s

(* This projection has one loss entry per target. Its log ID includes the
   full leadership and a distinct index. *)
LossEntry(x) == <<Leadership, x>>
PinOf(v, x) == <<v, LossEntry(x)>>
Pinned(v, x) == PinOf(v, x) \in s.pins
Acknowledged(v, x) == PinOf(v, x) \in s.acknowledgements
MayReserve(v, x) ==
    (v \notin s.unknown \/ Mutation = "reserve-without-clock")
    /\ (s.now >= s.fresh[v] \/ Mutation = "reserve-with-fresh-contact")
    /\ (x \notin s.lost \/ Mutation = "reserve-after-loss")
    /\ (Mutation = "promise-over-pin" \/ ~Pinned(v, x))
    /\ (Mutation # "global-pin" \/ \A target \in Pair: ~Pinned(v, target))

ReserveHold(v) ==
    LET m == s.pending[v] IN
    s' = IF v \in s.up /\ m # None /\ MayReserve(v, m.target) THEN
          IF m \in s.saved /\ Mutation # "rebase-retry" THEN [s EXCEPT !.retried = TRUE]
          ELSE [s EXCEPT !.saved = @ \cup {m},
                          !.hold[v][m.target] = Max(@, s.now + Duration + StopTail),
                          !.owed[v][m.target] = Max(@, s.now + Duration + StopTail)]
         ELSE s

Publish(v) ==
    LET m == s.pending[v] IN
    s' = IF v \in s.up /\ m # None /\ (m \in s.saved \/ Mutation = "reply-before-durable")
         THEN [s EXCEPT !.mail = @ \cup {m}] ELSE s

Drop(v) == s' = [s EXCEPT !.mail = {m \in @: m.voter # v}]

(* Each historical packet represents a valid signature from another
   context. Keeping these cases separate lets each binding be tested
   even where another field would usually differ as well. *)
Cached(x) ==
    LET q == s.request[x]
        variants == {[q EXCEPT !.target = Other(x)],
                     [q EXCEPT !.incarnation = 1],
                     [q EXCEPT !.generation = 0],
                     [q EXCEPT !.installation = 2],
                     [q EXCEPT !.epoch = 0],
                     [q EXCEPT !.activation = 1],
                     [q EXCEPT !.sent = q.sent + 1]} IN
    \E m \in variants: s' = [s EXCEPT !.mail = @ \cup {m}, !.saved = @ \cup {m}]

Bindings(m, q, mutation) ==
    /\ m.target = q.target \/ mutation = "wrong-target"
    /\ m.incarnation = q.incarnation \/ mutation = "wrong-incarnation"
    /\ m.generation = q.generation \/ mutation = "wrong-execution"
    /\ m.installation = q.installation \/ mutation = "wrong-installation"
    /\ m.epoch = q.epoch \/ mutation = "wrong-epoch"
    /\ m.activation = q.activation \/ mutation = "wrong-activation"
    /\ m.boot = q.boot \/ mutation = "old-boot"
    /\ m.challenge = q.challenge \/ mutation = "old-challenge"
    /\ m.sent = q.sent \/ mutation = "wrong-send"

Accept(x, m) ==
    LET q == s.request[x] expiry == m.sent + Duration
        live == x \in s.executing
        accepted == q # None /\ Bindings(m, q, Mutation)
                    /\ (live \/ Mutation = "revive-stopped")
                    /\ (s.now < expiry \/ Mutation = "accept-expired")
        genuine == q # None /\ Bindings(m, q, "none") /\ live
                   /\ s.now < expiry /\ m \in s.saved
        deadline == IF Mutation = "receipt-clock" THEN s.now + Duration ELSE expiry
    IN s' = [s EXCEPT !.seen = @ \cup {<<x, m>>},
                     !.repeated = @ \/ <<x, m>> \in s.seen,
                     !.reordered = @ \/ (s.last[x] # None /\ m.sent < s.last[x].sent),
                     !.observedLate = @ \/ s.now >= expiry,
                     !.last[x] = m,
                     !.authorised[x] = IF genuine THEN Max(@, expiry) ELSE @,
                     !.due[x] = IF accepted THEN Max(@, deadline) ELSE @,
                     !.executing = IF accepted THEN @ \cup {x} ELSE @,
                     !.carried[x] = IF accepted /\ deadline > s.due[x] THEN @ + 1 ELSE @]

ReceiveReply(x) ==
    LET reachable == {m \in s.mail: m.voter = x \/ ~s.split}
        deliverable == IF scenario \in {"both", "pinned", "singlePin"}
                       THEN {m \in reachable: m = s.request[x]} ELSE reachable
    IN IF deliverable = {} THEN s' = s ELSE \E m \in deliverable: Accept(x, m)

(* The supervisor may keep the existing execution under its established
   deadline when the host contact process restarts. A new request origin
   can reuse a local sequence number, so old packets remain meaningful. *)
HostRestart(x) ==
    s' = [s EXCEPT !.boot[x] = @ + 1, !.serial[x] = 0, !.request[x] = None]

HostClockBreak(x) ==
    s' = [s EXCEPT !.boot[x] = @ + 1, !.serial[x] = 0, !.request[x] = None,
                  !.executing = @ \ {x}, !.stopped = @ \cup {x},
                  !.tailUntil[x] = IF x \in s.executing THEN s.now + StopTail ELSE @]

Active(until, v) == until > 0 /\ (v \in s.unknown \/ until > s.now)
Held(v, x) == Active(s.hold[v][x], v)

(* D113: retain the outstanding rows across a break, then restart a
   full interval at the first trustworthy sample. owed is independent
   accounting for the promise obligation, including its stop tail. *)
Break(v, down) ==
    s' = [s EXCEPT !.unknown = @ \cup {v}, !.fresh[v] = 0,
                  !.pending[v] = IF down THEN None ELSE @,
                  !.up = IF down THEN @ \ {v} ELSE @,
                  !.pins = IF down /\ Mutation = "volatile-pin"
                           THEN {pin \in @: pin[1] # v} ELSE @,
                  !.hold[v] = [x \in Pair |->
                      IF Held(v, x) /\ Mutation # "forget-hold" THEN @[x] ELSE 0],
                  !.owed[v] = [x \in Pair |-> IF Active(@[x], v) THEN @[x] ELSE 0]]

ReadClock(v) ==
    s' = [s EXCEPT !.up = @ \cup {v}, !.unknown = @ \ {v},
                  !.hold[v] = [x \in Pair |->
                      IF Active(@[x], v) /\ Mutation # "no-rebase"
                      THEN s.now + Duration + StopTail ELSE @[x]],
                  !.owed[v] = [x \in Pair |->
                      IF Active(@[x], v) THEN s.now + Duration + StopTail ELSE @[x]]]

Contact(v) ==
    s' = IF ~s.split /\ s.up = Pair THEN [s EXCEPT !.fresh[v] = s.now + 2] ELSE s

StoreLoss(v, x) ==
    s' = IF v \in s.up /\ x \notin s.lost
         THEN IF Held(v, x) /\ Mutation # "loss-over-hold"
                 /\ (v = x \/ Mutation # "peer-hold-skip")
              THEN [s EXCEPT !.deferredByHold = @ \cup {<<v, x>>}]
              ELSE [s EXCEPT !.pins = @ \cup {PinOf(v, x)},
                             !.acknowledgements = @ \cup {PinOf(v, x)}]
         ELSE s

CommitLoss(x) ==
    s' = IF (~s.split \/ Mutation = "commit-during-split")
            /\ (s.now >= Ordinary + StopTail \/ Mutation = "skip-original-drain")
            /\ (CASE Mutation = "commit-without-pins" -> TRUE
                  [] Mutation = "commit-with-one-pin" -> \E v \in Pair: Acknowledged(v, x)
                  [] OTHER -> \A v \in Pair: Acknowledged(v, x))
         THEN [s EXCEPT !.lost = @ \cup {x},
                  !.lossAt[x] = s.now,
                  !.pins = {pin \in @ : pin[2] # LossEntry(x)},
                  !.acknowledgements = {ack \in @ : ack[2] # LossEntry(x)},
                  !.lossWhileHeld = @ \/ (\E v \in Pair: Active(s.owed[v][x], v))]
         ELSE s

Replace(x) ==
    s' = IF x \in s.lost \/ Mutation = "replace-before-loss"
         THEN [s EXCEPT !.replacements = @ \cup {x}] ELSE s

Advance ==
    /\ step < Len(Scenarios[scenario])
    /\ LET action == Scenarios[scenario][step+1] x == action.x IN
       CASE action.op = "tick" -> Tick
         [] action.op = "send" -> Ask(x)
         [] action.op = "stage" -> StageRequest(action.voter, x)
         [] action.op = "reserve" -> ReserveHold(x)
         [] action.op = "emit" -> Publish(x)
         [] action.op = "receive" -> ReceiveReply(x)
         [] action.op = "drop" -> Drop(x)
         [] action.op = "cached" -> Cached(x)
         [] action.op = "host-restart" -> HostRestart(x)
         [] action.op = "host-clock" -> HostClockBreak(x)
         [] action.op = "voter-down" -> Break(x, TRUE)
         [] action.op = "clock-break" -> Break(x, FALSE)
         [] action.op \in {"voter-up", "clock-read"} -> ReadClock(x)
         [] action.op = "contact" -> Contact(x)
         [] action.op = "pin-home" -> StoreLoss(x, x)
         [] action.op = "pin-peer" -> StoreLoss(Other(x), x)
         [] action.op = "commit" -> CommitLoss(x)
         [] OTHER -> Replace(x)
    /\ step' = step + 1 /\ UNCHANGED scenario

Spec == Init /\ [][Advance \/ (Toggle /\ UNCHANGED <<scenario, step>>)]_vars

(* Physical stopping has a bounded tail. The original and replacement
   count separately even if their logical workload identity is shared. *)
Live(x) ==
    (IF x \in s.executing \/ s.now < s.tailUntil[x] THEN {<<x, 1>>} ELSE {})
    \cup (IF x \in s.replacements THEN {<<Other(x), 2>>} ELSE {})
DeadlineSound == \A x \in s.executing: s.now < s.due[x]
BindingPolicy == \A x \in Pair: s.due[x] <= s.authorised[x]
PromiseBacked == \A x \in s.executing:
    s.due[x] > Ordinary => \E v \in Pair: s.owed[v][x] >= s.due[x] + StopTail
NoRevival == s.executing \cap s.stopped = {}
NoLossWithHold == ~s.lossWhileHeld
NoDuplicate == \A x \in Pair: Cardinality(Live(x)) <= 1

AtEnd(name) == scenario = name /\ step = Len(Scenarios[name])
BothContinue ==
    AtEnd("both") /\ s.splitSince <= 1 /\ s.executing = Pair /\ s.pins = {} /\ s.replacements = {}
    /\ \A x \in Pair: s.carried[x] = 2
PinnedStops ==
    AtEnd("pinned") /\ s.splitSince <= 1 /\ Live(1) = {} /\ s.executing = {2}
    /\ (\A v \in Pair: Pinned(v, 1)) /\ s.carried[2] = 1 /\ s.replacements = {}
SplitProgress == (AtEnd("both") /\ s.splitSince <= 1) => BothContinue
PinProgress == (AtEnd("pinned") /\ s.splitSince <= 1) => PinnedStops
NoBothContinue == ~BothContinue
NoPinnedStops == ~PinnedStops
NoSinglePinStops ==
    ~(AtEnd("singlePin") /\ s.splitSince <= 1 /\ Live(1) = {} /\ s.executing = {2}
      /\ Pinned(1, 1) /\ ~Pinned(2, 1) /\ s.carried[2] = 1 /\ s.replacements = {})
NoLostReplyRetry == ~(AtEnd("dropped") /\ s.repeated /\ s.carried[1] = 1)
NoReorderedReply == ~(AtEnd("reordered") /\ s.reordered /\ s.carried[1] = 1)
NoLateReply == ~(AtEnd("late") /\ s.observedLate /\ Live(1) = {})
NoVoterRetry == ~(AtEnd("voterAfter") /\ s.retried /\ s.carried[1] = 1 /\ s.lost = {})
NoDurableRetryAfterCrash ==
    ~(AtEnd("voterBefore") /\ s.carried[1] = 1 /\ Cardinality(s.saved) = 1)
NoReplyAcrossHostRestart ==
    ~(AtEnd("hostBefore") /\ s.last[1].boot = 1 /\ s.boot[1] = 2 /\ s.carried[1] = 0)
NoReservedReplyAcrossHostRestart ==
    ~(AtEnd("hostAfter") /\ s.last[1] \in s.saved /\ s.last[1].boot = 1
      /\ s.boot[1] = 2 /\ s.carried[1] = 0)
NoReplyAfterHostClockBreak ==
    ~(AtEnd("hostClock") /\ s.last[1].boot = 1 /\ s.boot[1] = 2 /\ 1 \notin s.executing)
NoDrainThenReplace ==
    ~(AtEnd("hold") /\ s.carried[1] = 1 /\ s.cuts = 2 /\ s.healedAt = 4
      /\ <<1, 1>> \in s.deferredByHold /\ s.lossAt[1] = 7 /\ Live(1) = {<<2, 2>>})
NoClockDrainThenReplace ==
    ~(AtEnd("clock") /\ s.carried[1] = 1 /\ <<1, 1>> \in s.deferredByHold
      /\ s.lossAt[1] = 10 /\ Live(1) = {<<2, 2>>})
NoPeerHoldDrain ==
    ~(AtEnd("peerHold") /\ s.cutWithBothHolds /\ s.healedAt = 4
      /\ <<2, 1>> \in s.deferredByHold /\ <<1, 1>> \notin s.deferredByHold
      /\ s.carried[1] = 1 /\ s.lossAt[1] = 7)
NoSharedVoterPin ==
    ~(AtEnd("sharedVoter") /\ <<1, 1>> \in s.deferredByHold
      /\ ~Held(1, 1) /\ Held(1, 2) /\ Pinned(1, 1)
      /\ s.carried[2] = 1 /\ 2 \in s.executing)
NoRestartedPinCommit ==
    ~(AtEnd("restartPin") /\ s.lossAt[1] = 4 /\ s.saved = {}
      /\ Live(1) = {<<2, 2>>})
=============================================================================
