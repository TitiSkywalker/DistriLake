# Ideas parked for later

## Per-module parallelism from instructions only (work / span)

Not needed for paradigm 1 (one core per compile, time = w(v)/i). Noted for when the model
needs to know how many cores a module can use.

* **Tool:** `treant.profile.ModuleTracer` (Treant repo) runs one compile under Lean's trace
  profiler plus `perf record -e instructions:u`, and attributes instructions to each task
  inside the module (commands on the main thread, each `elaborating proof of X` on a worker).
* **Gives:** `w(v)` (total instructions), `span(v)` (instructions on the longest chain of tasks that
  must run in order), usable cores `a(v) = w(v) / span(v)`. All three are instruction counts, so they
  are load-independent. No CPU time involved.
* **Time model it enables:** a compile on `c` free cores takes about `max(span(v), w(v)/c) / i`;
  one core is `w(v)/i` (the current model), unlimited cores `span(v)/i`.
* **Earlier data (NS, November):** the heaviest critical-path modules use 2.2–3.8 cores, e.g.
  CorrectionInitialization 363 G work / 133 G span ≈ 2.7.
* **Cost:** about 10–20 % slower compiles and large profiles; sampling every 20 M instructions,
  spans repeat within ~1 %. Trace only the heaviest ~10 % of modules (most of the work); assume 1
  core for the rest.
* **To do before use:** adapt the tracer to run inside a worker VM against a direct `lean` call
  (it was written for host builds through Lake).
* **Why it matters:** the N = 3 plan-1 run finished at 0.76× the `w/i` prediction. Big modules
  ran faster than one core allows, because their proofs were elaborated in parallel.
