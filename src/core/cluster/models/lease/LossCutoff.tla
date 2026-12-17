----------------------------- MODULE LossCutoff -----------------------------
EXTENDS Naturals

CONSTANT Mutation
VARIABLES loss, sourceLive, revocation, excluded, replacementLeader, enabled, qualified, role, leader
settings == <<enabled, qualified, role>>
vars == <<loss, sourceLive, revocation, excluded, replacementLeader, settings, leader>>

Init ==
    /\ loss = "none"
    /\ sourceLive = TRUE
    /\ revocation = FALSE
    /\ excluded = FALSE
    /\ replacementLeader = 0
    /\ leader = 1
    /\ enabled \in BOOLEAN
    /\ qualified \in BOOLEAN
    /\ role \in {"host", "voter", "learner"}

(* The D111 timing models supply the stopped-source premise. SourceAuthority
   represents an admission, renewal or durable promise. Elect changes the
   leader between two conflicting local preferences while bootstrap settings
   remain immutable. The model omits Raft election mechanics, late replicas,
   operation receipts and the observer/drain clock. ConfirmMesh abstracts
   successful read-back or deadline drain. *)
Stop ==
    /\ sourceLive
    /\ sourceLive' = FALSE
    /\ UNCHANGED <<loss, revocation, excluded, replacementLeader>>

SourceAuthority ==
    /\ loss # "closed" \/ Mutation = "renew-after-loss"
    /\ sourceLive' = TRUE
    /\ UNCHANGED <<loss, revocation, excluded, replacementLeader>>

CommitInertLoss ==
    /\ loss = "none"
    /\ ~sourceLive
    /\ loss' = "inert"
    /\ UNCHANGED <<sourceLive, revocation, excluded, replacementLeader>>

CommitCutoff ==
    /\ loss # "closed"
    /\ IF Mutation = "local-enable" THEN leader = 1
       ELSE enabled \/ Mutation = "default-enabled"
    /\ qualified \/ Mutation = "skip-profile"
    /\ role = "host" \/ (role = "voter" /\ Mutation = "allow-voter")
                     \/ (role = "learner" /\ Mutation = "allow-learner")
    /\ ~sourceLive
    /\ loss' = "closed"
    /\ UNCHANGED <<sourceLive, revocation, excluded, replacementLeader>>

Revoke ==
    /\ ~revocation
    /\ loss = "closed" \/ (loss = "inert" /\ Mutation = "use-inert-loss")
                       \/ Mutation = "skip-loss"
    /\ revocation' = TRUE
    /\ UNCHANGED <<loss, sourceLive, excluded, replacementLeader>>

ConfirmMesh ==
    /\ revocation \/ Mutation = "skip-revocation"
    /\ excluded' = TRUE
    /\ UNCHANGED <<loss, sourceLive, revocation, replacementLeader>>

MayReplace == Mutation # "local-disable" \/ leader = 1

Replace ==
    /\ MayReplace
    /\ excluded \/ Mutation = "skip-gate"
    /\ replacementLeader = 0
    /\ replacementLeader' = leader
    /\ UNCHANGED <<loss, sourceLive, revocation, excluded>>

Elect ==
    /\ leader' = 3 - leader
    /\ UNCHANGED <<loss, sourceLive, revocation, excluded, replacementLeader>>

Next == /\ UNCHANGED settings
        /\ Elect \/ (UNCHANGED leader /\
            (Stop \/ SourceAuthority \/ CommitInertLoss \/ CommitCutoff
             \/ Revoke \/ ConfirmMesh \/ Replace))
Spec == Init /\ [][Next]_vars
DestinationLive == replacementLeader # 0
NoDuplicate == ~(sourceLive /\ DestinationLive)
PlacementRequiresProof == DestinationLive =>
    enabled /\ qualified /\ role = "host" /\ loss = "closed" /\ revocation /\ excluded
ClosedLossRetainsAuthority == (enabled /\ loss = "closed") => MayReplace
NoReplacement == ~DestinationLive
NoReplacementUnderSecondLeader == replacementLeader # 2
=============================================================================
