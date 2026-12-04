# TODO

Two lists: the defects found while reading the implementations, and the hand-written code that
an existing crate should replace. Line numbers are from the tree at the time of the review; they
move.

## Progress

**Done:** all of section 1 (1.1-1.7; the progress-bar double-print is moot because indicatif
replaced that code) and 2.1, 2.2, 2.3, 2.5, 2.6, 2.7, 2.8. Verified on the merged tree:
`cargo test --workspace` (5 cli + 39 core + 6 net + 8 protocols), `cargo clippy --workspace
--all-targets`, `cargo fmt --check`, and `tests/e2e.sh`, `tests/dlake_e2e.sh`,
`tests/supernode_e2e.sh` all pass.

**Open by choice:** 2.4 — implemented, reviewed, and withdrawn (see the note there): bincode
takes away the op discriminator, so different protocols' messages decode into each other and the
loud "unexpected op" check disappears, and bincode 1.3's decode-side limit is inert for slice
input, so the documented allocation bound would be false. 2.9: socket2 (keepalive) and rayon
(the import batches) are applied; perf's JSON output, path-clean and backoff remain optional.

Note the deliberate migration from 2.8: `dlake::VERSION` is now 2 and fingerprints are blake3
(64 hex characters), so a `.dlake` written before this change is refused on purpose. Regenerate it
with `dlake profile`. Also from 1.2: `dlake build` now validates `t` from `config.toml` through the
same path, so a negative or NaN `t` errors instead of panicking.

---

## 1. Defects

### 1.1 `srcDir` is honoured on some paths and ignored on others (high) — done

`workspace.rs` reads `srcDir` from `lakefile.toml`/`lakefile.lean` into `Workspace::src_root`, and
`profile` and `dag` use it (`dlake.rs:236`, `main.rs:133`). Three other call sites pass
`ws.root` where they mean `ws.src_root`:

| site | passes | should pass |
|---|---|---|
| `main.rs:152` — `distrilake costs` → `Dag::load` | `ws.root` | `ws.src_root` |
| `main.rs:319` — `inputs()` → `Dlake::load` | `ws.root` | `ws.src_root` |
| `main.rs:325` — `dlake::dag_mismatch` | `ws.root` | `ws.src_root` |

`Dlake::load` re-checks that every module's source exists under the root it is given
(`dlake.rs:101-108`), so for any project with `srcDir` it reports a valid `.dlake` as stale
("… is missing (stale DAG?)") and `dlake build` is unusable. `distrilake costs` fails the same
way. No test covers `srcDir`, which is why this survives.

Fix: use `ws.src_root` at all three sites, and add a `srcDir` fixture to the unit tests
(`workspace.rs` already has a test for parsing `srcDir`; extend it to `Dlake::load`).

### 1.2 `--t` panics instead of erroring (medium) — done

`main.rs:230`:

```rust
Duration::from_secs_f64(arg(&args, "--t").map_or(Ok(0.1), |t| t.parse())?)
```

`Duration::from_secs_f64` panics on a negative or NaN value, and `"-1".parse::<f64>()` /
`"nan".parse::<f64>()` both succeed. So `distrilake manager --protocol 3 --t -1` aborts with a
panic. The config path validates `t >= 0` (`config.rs:180`); the legacy CLI does not.

Fix: validate after parsing (`ensure!(t.is_finite() && t >= 0.0, "--t must be a non-negative
number")`).

### 1.3 `.dlake` validates the number of costs, not the set (medium) — done

`dlake.rs:116-122`:

```rust
ensure!(dl.costs.len() == dag.modules.len(),
        "{}: {} costs for {} modules", ...);
```

A costs map with one unknown module and one missing module has the right length and passes. The
missing cost then surfaces during the build as `no cost w(v)` on a worker. Compare the key sets
(or drop the entries that are not in the DAG and require the remaining count to match).

### 1.4 Dead worker-id validation (low) — done

`config.rs:193-200`: the worker branch asserts `self.workers.is_none()`, then has

```rust
if let Some(w) = self.workers { ensure!(self.id >= 2 && self.id <= w + 1, ...) }
```

which can never run. The id range is only enforced later by the manager's `admit` (or not at all
until then). Either drop the branch or let the worker declare `workers` so the check is real.

### 1.5 Trace messages skip the supernode fingerprint (low) — done

`merge_trace.rs:43-46` builds the exchange message with `dag`, `costs`, `project` and `token`, but
no `supernodes`, and `check_msg` (`merge_trace.rs:48-70`) compares exactly those. `Hello::check`
does compare it. The build hello already gates the run, so this is asymmetry rather than an open
hole — but the trace all-reduce should not be the one link that accepts a node with a different
partition.

### 1.6 README describes an older CLI (low) — done

`README.md` documents `distrilake dag|costs|manager|worker|peer|trace` only. It does not mention
`dlake profile|check|build`, the `.dlake` file, `supernode`, `save_trace`, or the shared-disk
transfer rule that `config.rs` and `protocol4.rs` already implement (and that `theory/protocol.md`
now documents). The module docs also say `dlake …` while the binary is `distrilake`. One name and
one doc.

### 1.7 Small ones — done

* `common.rs:22` — `missing.get_mut(k).unwrap()`: correct only because every caller builds
  `missing` over `dag.deps`; make the invariant explicit (`with_context`) or take a map that cannot
  miss.
* `manager.rs:262-269` — the `upload` trace record is written before the sender's ownership is
  checked, so a misbehaving worker can inject trace entries.
* `costs.rs:133-138` — `Progress::finish` re-runs `update`, printing the final bar twice on a tty.
* `merge_trace.rs:187-195` — `sort()` unwraps `partial_cmp`: a NaN `ts` from a hand-written trace
  file panics the merge. Use `total_cmp`.

---

## 2. Replace hand-written code with crates

The aim is fewer lines of code we maintain, not fewer dependencies for their own sake. Estimates
are net lines removed; the safety wins are listed where they matter more than the count.

### 2.1 `clap` (derive) — CLI parsing — done

Replaces `arg`/`flag`/`need` (`main.rs:62-74`), `positional` (`main.rs:302-304`) and every
`need(&args, "--root")`-style lookup, plus the usage strings scattered through the module doc.

```rust
#[derive(Parser)]
enum Cmd {
    Dag { #[arg(long)] root: PathBuf, #[arg(long)] out: Option<PathBuf>, #[arg(long)] scan_imports: bool },
    Costs { #[arg(long)] root: PathBuf, #[arg(long)] dag: PathBuf, #[arg(long)] out: PathBuf,
            #[arg(long, default_value_t = 1)] jobs: usize, #[arg(long)] events: Option<PathBuf> },
    Worker { #[arg(long)] node: usize, #[arg(long, env = "DISTRILAKE_TOKEN")] token: Option<String>, .. },
    Peer   { #[arg(long, value_delimiter = ',')] peers: Vec<String>, .. },
    Trace  { out: PathBuf, traces: Vec<PathBuf> },
    Profile { project: PathBuf, .. }, Check { config: PathBuf }, Build { config: PathBuf },
}
```

Wins: `--peers a,b` via `value_delimiter`, `$DISTRILAKE_TOKEN`/`$LEAN` via `env`, generated
`--help`, and missing/extra arguments become clap errors instead of `bail!` strings. ~50 lines
removed, and the `distrilake trace OUT a b c` positional slicing (`main.rs:112`) disappears.

### 2.2 `serde` derive — `config.toml` — done

`config.rs:47-162` hand-checks the key whitelist, hand-converts integers and strings, and builds
the struct field by field (~65 lines). With `#[derive(Deserialize)]` and
`#[serde(deny_unknown_fields)]` the whitelist, the type errors and the "required key" messages all
come from serde + `toml`; keep `validate()` for the cross-field rules (roles, supernode coverage).

```rust
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    protocol: String, id: usize,
    #[serde(default)] manager_addr: Option<String>,
    #[serde(default)] worker_addr: Vec<String>,
    #[serde(default)] supernode: Option<Vec<Vec<usize>>>,
    #[serde(default)] secret_key: Option<String>,
    lean_project: PathBuf, lean_dag: PathBuf,
    #[serde(default)] save_trace: Option<PathBuf>,
    workers: Option<usize>, listen: Option<String>, n: Option<usize>,
    #[serde(default = "default_t")] t: f64, lean: Option<PathBuf>,
}
```

`serde_path_to_error` gives the key name in the error. ~50 lines removed. This also fixes 1.4
naturally (the `workers`/role rules become explicit in `validate`).

### 2.3 `serde` enums — the wire messages — done

Today every message is built with `json!` and read with `h["op"].as_str()` plus per-field
`as_u64()`/`as_str()` defaults (`manager.rs:318-353`, `worker.rs:248-269`, `protocol4.rs:528-561`,
`proto.rs:86-125`, `merge_trace.rs`). A missing field silently becomes `0`/`""`.

```rust
#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum ToWorker { Build { m: String }, Refuse { m: String }, Bundle { m: String },
                Ready { m: String }, Finish { ok: bool } }
```

Wins: exhaustiveness (a new op cannot be forgotten on one side), no stringly-typed dispatch, and
the `done` log/seconds fields become typed. This is a safety win first; the line count is roughly
neutral because the enum definitions cost lines.

Done as `CentralMsg` (`centralized/msg.rs`), `PeerMsg` (`protocol4.rs`) and `TraceWire`
(`merge_trace.rs`); the tests assert the JSON keeps the old shape, including the request that
omits `workload` and the vote that keeps `null`. The trace exchange now also checks the supernode
fingerprint (1.5). The hello stays a `Value`, because its check reports field-by-field mismatches,
and trace records stay `Vec<Value>` because they are deliberately unstructured.

### 2.4 `bincode` (or `postcard`) — header and bundle payloads — rejected after review

The frame layer (`proto.rs:34-54`, ~20 lines) should stay: the explicit length prefix is the DoS
guard (`MAX_HEADER`/`MAX_BUNDLE`). What it carries need not be JSON.

* Headers: `bincode::serde::encode_to_vec(&msg, config)` / `decode_from_slice(&frame, config)`
  with the same `with_limit` cap.
* Bundles: the manual entry codec (`proto.rs:128-178`, ~50 lines with bounds checks) becomes
  `Vec<(String, Vec<u8>)>` through bincode; keep the path validation (or use `camino` for UTF-8
  path handling and a `Component::Normal` check).
* Also shrinks traffic: Lean oleans are binary, JSON only wraps them in base64-free but verbose
  framing anyway; message headers get ~40 % smaller.

Caveat: this changes the wire format. All nodes must run the same binary; the hello rejects a
mismatch, but with a confusing message unless the version is bumped.

**Rejected after implementation and review.** With bincode the message enums lose their `op`
discriminator, and because the format is not self-describing, messages of different protocols
decode into each other — `CentralMsg::Build` and `PeerMsg::Ready` have the same layout — so a
mis-wired node that used to fail with "unexpected op" would silently misbehave. bincode 1.3's
decode-side `with_limit` is also inert for slice input, so the documented allocation bound would
be false. The JSON headers cost a few dozen bytes per message and stay debuggable; the manual
bundle codec is ~50 tested lines, and the frame layer already carries the size caps.

### 2.5 `tempfile` — temp dirs and atomic writes — done

* `workspace.rs:141-149` — one perf output file per module named by pid.
* `lean_imports.rs:94-120` — per-batch dir `dl-imports-{pid}-{id}`, removed by hand.
* `costs.rs:372-376` — write `{out}.tmp`, then rename.
* The test modules — `std::env::temp_dir().join(format!("dl-…-{pid}"))` plus manual
  `remove_dir_all`, in five places.

`tempfile::TempDir` cleans up on drop (including on panic/early return), `NamedTempFile::persist`
is the atomic rename, and pids stop being part of file names. ~20 lines removed and the stale-temp
failure mode disappears.

### 2.6 `walkdir` — recursive directory listing — done

The same nine-line `fn walk` is copied three times: `dag.rs:267-277`, `dlake.rs:198-211`, and used
by `dag::from_sources` / `dlake::fingerprint`. `walkdir::WalkDir::new(dir).sort_by_file_name()`
with a filter replaces all of them (and handles symlink loops, which the current recursion does
not). ~20 lines removed.

### 2.7 `indicatif` — the costs progress bar — done

`costs.rs:79-153` (`Progress` + `eta_text`, ~75 lines) re-implements a bar, a rate, an ETA and a
non-tty summary. `indicatif::ProgressBar` with `{bar} {pos}/{len} {per_sec} ETA {eta}` gives the
same output in ~10 lines and handles width, refresh and finish. ~60 lines removed.

### 2.8 `blake3` (or `xxhash-rust`) — fingerprints — done

`dag::fingerprint` (`dag.rs:257-265`) and `dlake::Fnv` (`dlake.rs:127-148`) hand-roll FNV-1a with
a length-delimited field encoding. `blake3::Hasher::update` + `finalize().to_hex()` (or
`xxhash_rust::xxh3::Xxh3`) replaces the Fnv struct and both functions: ~25 lines removed, a much
lower collision rate, and the `field(name, bytes)` helper becomes two lines.

Migration: every fingerprint changes, so bump `dlake::VERSION` and regenerate `.dlake` files; mixed
binary versions must not build together (they already refuse, but see 2.4).

### 2.9 Optional, smaller

| crate | replaces | note |
|---|---|---|
| `serde_json` (already a dep) + `perf stat -j` | `parse_perf` (`workspace.rs:221-237`) | perf emits one JSON object per event with `-j`; the CSV parser and its "`<not supported>`" special case go away |
| `socket2` — done | raw `set_nodelay`/timeouts (`comm/mod.rs:175-176`) | enables TCP keepalive, which is the only way a silent peer is ever noticed; it does not fix protocol 4's blocking-round semantics, but makes the failure visible |
| `rayon` — done | `std::thread::scope` batching (`lean_imports.rs:61-86`) | the parallel import dump is a clean `par_iter().map(batch).collect::<Result<_>>()`; worth it only if more batch work follows |
| `path-clean` / `camino` | bundle name checks (`proto.rs:164-170`) | `Component::Normal`-only, UTF-8 paths; the hand check is correct today, this makes it obvious |
| `backoff` | `connect` backoff (`comm/mod.rs:203-216`), `retry` (`merge_trace.rs:175-185`) | two copies of the same 12-line loop; low value, listed for completeness |

### 2.10 Keep what is genuinely bespoke

* **Lean header parsing.** No crate parses Lean. The `lean --run` + `Parser.parseHeader` path
  (`lean_imports.rs`) is already the right reuse; the string scanner stays only as the fallback.
* **Lake glob semantics** (`workspace.rs:27-37`): `Foo.+` vs `Foo.*` is not globset's `**` vs `*`;
  teaching a crate this would be more code, not less.
* **`leanOptions` flattening** (`workspace.rs:241-254`): Lake's dotted-key rule, not TOML's.
* **The frame length prefix** (`proto.rs:34-54`): the crate that would replace it (tokio-util's
  codec) brings an async runtime; the 20 lines are the price of staying on std.
* **The protocol state machines** themselves: nothing to reuse, they are the contribution.

### 2.11 Suggested order

1. 1.1 and 1.2 — small, real, no dependency changes.
2. `clap`, `walkdir`, `tempfile`, `indicatif`, serde for `config.toml` — mechanical, each independent,
   ~200 lines net and no wire/format change.
3. `blake3` with the `VERSION` bump and a `.dlake` regeneration.
4. typified wire messages and `bincode`, last, because it changes the format every node must agree on.

Rough total from step 2: ~250 lines of maintained code removed; steps 3-4 add the larger safety
win at roughly neutral line count.
