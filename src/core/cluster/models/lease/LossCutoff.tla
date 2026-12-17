----------------------------- MODULE LossCutoff -----------------------------
EXTENDS Naturals

CONSTANT Mutation
VARIABLES loss, sourceLive, revocation, excluded, destinationLive, enabled, qualified, role
settings == <<enabled, qualified, role>>
vars == <<loss, sourceLive, revocation, excluded, destinationLive, settings>>

Init ==
    /\ loss = "none"
    /\ sourceLive = TRUE
    /\ revocation = FALSE
    /\ excluded = FALSE
    /\ destinationLive = FALSE
    /\ enabled \in BOOLEAN
    /\ qualified \in BOOLEAN
    /\ role \in {"host", "voter", "learner"}

(* D111 and the existing timing models supply the stopped-source premise.
   SourceAuthority represents a new admission, renewal or durable promise. *)
Stop ==
    /\ sourceLive
    /\ sourceLive' = FALSE
    /\ UNCHANGED <<loss, revocation, excluded, destinationLive>>

SourceAuthority ==
    /\ loss # "closed" \/ Mutation = "renew-after-loss"
    /\ sourceLive' = TRUE
    /\ UNCHANGED <<loss, revocation, excluded, destinationLive>>

CommitInertLoss ==
    /\ loss = "none"
    /\ ~sourceLive
    /\ loss' = "inert"
    /\ UNCHANGED <<sourceLive, revocation, excluded, destinationLive>>

CommitCutoff ==
    /\ loss # "closed"
    /\ enabled \/ Mutation = "default-enabled"
    /\ qualified \/ Mutation = "skip-profile"
    /\ role = "host" \/ (role = "voter" /\ Mutation = "allow-voter")
                     \/ (role = "learner" /\ Mutation = "allow-learner")
    /\ ~sourceLive
    /\ loss' = "closed"
    /\ UNCHANGED <<sourceLive, revocation, excluded, destinationLive>>

Revoke ==
    /\ ~revocation
    /\ loss = "closed" \/ (loss = "inert" /\ Mutation = "use-inert-loss")
                       \/ Mutation = "skip-loss"
    /\ revocation' = TRUE
    /\ UNCHANGED <<loss, sourceLive, excluded, destinationLive>>

ConfirmMesh ==
    /\ revocation \/ Mutation = "skip-revocation"
    /\ excluded' = TRUE
    /\ UNCHANGED <<loss, sourceLive, revocation, destinationLive>>

Replace ==
    /\ excluded \/ Mutation = "skip-gate"
    /\ destinationLive' = TRUE
    /\ UNCHANGED <<loss, sourceLive, revocation, excluded>>

(* A crash or election stutters over these committed facts. *)
Next == /\ UNCHANGED settings
        /\ Stop \/ SourceAuthority \/ CommitInertLoss \/ CommitCutoff
           \/ Revoke \/ ConfirmMesh \/ Replace
Spec == Init /\ [][Next]_vars
NoDuplicate == ~(sourceLive /\ destinationLive)
PlacementRequiresProof == destinationLive =>
    enabled /\ qualified /\ role = "host" /\ loss = "closed" /\ revocation /\ excluded
NoReplacement == ~destinationLive
=============================================================================
