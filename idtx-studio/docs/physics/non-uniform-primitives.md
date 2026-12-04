# Non-uniform primitive collider fidelity

`idtx-physics::scale_shape` preserves per-axis cuboids and uniformly scaled
primitives. Spheres become ellipsoidal convex geometry; cylinders/cones preserve
elliptical cross-sections and authored X/Y/Z axes. Capsules use deformed convex
end caps whenever longitudinal and radial factors differ.

Curved fallbacks use 64 azimuth / 32 polar subdivisions and known convex mesh
topology. They bypass the scanned-mesh hull's 96-vertex reduction and border
rounding. A 64-entry per-physics-thread cache reuses final shapes; fallback scale
keys are rounded within approximately one part per million to avoid rebuilds
caused solely by decomposition round-off. Each fallback has fixed bounded
topology; no runtime QuickHull is required.

The surface/support-plane tolerance is **0.25% of the largest scaled radial
dimension + 10 µm**. The absolute term and the published tolerance are in metres;
stage-space dimensions are multiplied by `metersPerUnit`. Cuboid dimensions stay
exact apart from normal floating-point arithmetic. The fallback adds no collision
skin/border; solver contact/slop tolerances remain independent of shape geometry.
Scales must be finite, positive, larger than 1e-6, and have an aspect ratio at most
1000:1. Reflections, degenerate transforms and parent-induced shear are explicitly
reported and the invalid collider is removed rather than averaged.
Correcting the collider or parent transform rebuilds rejected colliders and
refreshes their readiness without requiring a stage reload.

Authored, behavior, manipulation and replicated transform notices dirty the
affected bodies (including descendants of moved/scaled parents). Reconciliation
recomputes mass/inertia using existing authored mass/density rules, preserves
velocity and grab suspension, and retains the **new** scale in solver write-back.
Static transform edits update the solver pose too. The solver's own unchanged
write-back does not cause a recursive rebuild.

`Physics::collider_status(entity)` reports no collider, pending, ready or failed,
plus a diagnostic and surface tolerance. Local/shared SceneEdit receipts settle
after matching physics reconciliation; an unsupported collider transform fails
the receipt. Reference-spawn behavior readiness retains its existing meaning;
query the concrete collider/body's status before claiming physics interaction
readiness. No-PhysicsScene stages continue to use analytic picking without a
simulated collider.

Headless tests sample support planes of the **final Parry shapes** for uniform,
single-axis, two-axis and fully unequal scales, all axial orientations, ray hits
and ellipsoid mass. Existing resting-body/grab regressions also remain applicable.
Physical target regression and shared two-client interaction runs are part of the
FR-010 hardware acceptance matrix.
