--------------------------- MODULE RecoveryLogIds ---------------------------
EXTENDS Naturals

(* OpenRaft's advanced leader ID orders by term and leader node ID.
   The full log ID then orders by index within a leader's log. *)
LogIdAtLeast(a,b) ==
    \/ a[1] > b[1]
    \/ /\ a[1] = b[1]
       /\ \/ a[2] > b[2]
          \/ a[2] = b[2] /\ a[3] >= b[3]
=============================================================================
