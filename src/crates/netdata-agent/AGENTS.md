# Rules for the crate `netdata-agent`

This directory is part of the Netdata repository. Follow the root [AGENTS.md](../../../AGENTS.md) and
[src/crates/AGENTS.md](../AGENTS.md).

The crate is the one place where Rust code inside the Agent calls the Agent's C code. It gives safe types over the Agent's
data. How to use it is in the documentation of [src/lib.rs](src/lib.rs). This file is for who changes it.

## What belongs here

- Every function of C that Rust in the daemon calls MUST be declared in `src/sys`, also one of a library. No other crate of
  the daemon has an `extern "C"` block with declarations. The one exception is SQLite, which only
  [netdata-database](../netdata-database) calls, through `rusqlite`. It declares only the functions of the extension `recover`,
  which `rusqlite` does not have. The test `tests/one_interface.rs` checks both.
- A module MUST follow an area of the Agent's C source, such as the hosts, and not the wish of one user. The crate knows
  nothing of the language or the protocol of its users: no PromQL.
- A function MUST come together with its first user in product code. There is no code for later. Only the area `play` is for
  tests: what the player of the scenarios does in place of collectors, children and Cloud.
- Rust MUST NOT read a field of an existing C structure. It holds pointers to types that it does not know, and values
  cross in small `repr(C)` types made for it.

## The two sides

- `src/sys/` has the declarations, one file for each area, and nothing else. The first line of a file names the C files.
  The comment of a declaration is the contract that the C code implements. It MUST say:
  - who owns each reference afterwards, and what gives it back;
  - what is written for each result;
  - how long borrowed bytes live;
  - which pointers may be null, when it differs from the rules at the top of `src/sys/mod.rs`;
  - which locks are taken inside, and whether C asks the `Poll`;
  - which locks the caller may hold, when it is more than none.
- `build.rs` makes `netdata-agent.h` from `src/sys`, with the comments. You MUST NOT write or edit a header.
- The C functions of an area live in a file `*-rust.c` beside the C code of that area. The file MUST include
  `netdata-agent.h`, so the compiler compares the signatures. Their names are `nd_agent_<area>_<verb>`.
- A C function MUST NOT hold a lock when it returns, and C MUST NOT call the user's code while it holds one. An exception
  needs a reason, and the contract MUST name the lock.
- What C can refer to, such as a host or a chart, is walked one item after the other. Each step gives a reference.
- A small set behind one lock, such as the labels or the texts of a chart, comes from one C function, taken under one lock.
- A callback or a result that says whether to go on is `true` for "go on".
- Bytes and texts without a terminator are `Bytes`. C makes them with the functions of `src/daemon/rust-bytes.h`.
- A type in `src/sys` MUST have a fixed size, `i64` for a time, or be `usize` where C has `size_t`. It MUST NOT be
  `c_long` or `time_t`.
- An enum of the Agent MUST NOT be declared in Rust. C maps it with a `switch` to an enum or a `bool` made for Rust.
- An enum that C returns or writes MUST be a `MaybeUninit` of it in `sys`, with a `given_by_c!` line. Read it with `known`,
  and take `None` for a failure.

## The safe types

- A handle is a struct with a `NonNull` that owns one reference. Its documentation has an `Invariant:`, and its `Drop`
  gives the reference back. A child owns its parent, and gives back itself first.
- A handle is not `Send`. An exception needs an `unsafe impl` with the C code that allows it.
- Each `unsafe` block has a `// SAFETY:` line that names why it holds.
- An error is a small enum for one operation. What is only absent is `None`. Texts for people belong to the user of the
  crate.

## Tests

- Each function MUST have a proof that both sides agree:
  - One that `cargo test` of a crate reaches has a fake, and a shared case that runs on the fake and in the Agent.
  - Any other one is called by a test in the real Agent: `-W healthconfigtest`, `-W alertqueuetest`, or a scenario of
    [tests/health-engine](../../../tests/health-engine/README.md). A fake that only writes down what it is told proves
    nothing. Its name goes into the list in `tests/one_interface.rs`, which checks that each function has one of the two.
- `src/fake/` is the Agent for `cargo test`. Each file belongs to the file of `src/sys` with the same name.
  - A fake function is defined with `agent_functions!`: it compares the signatures.
  - The fake MUST refuse what the Agent does not survive.
  - The feature `fake` MUST be used in `[dev-dependencies]` only. Linkers take the fake in place of the real functions
    without an error, so `build.rs` stops when the Agent's build turns it on.
- `src/cases.rs` has what the Agent and the fake must both do. A new behaviour of C that Rust relies on MUST get a case
  there. A change that the case needs is a step in `src/sys/cases.rs`, implemented twice: by the fake and by the C code
  of the Agent's tests.
- `src/tests.rs` has the rest: races, the order of releases, and the fake itself.
- Misuse that must not compile is a `compile_fail` example with its error code. It MUST have a twin that compiles and
  differs only in the misuse, because only a nightly compiler checks the code.

## Rust that C calls

A component that C calls, such as health, has its functions in one file `src/interface.rs` of its own crate, and its
`build.rs` makes the header. They are about the component, so they do not belong here. The same rules hold for them, and:

- Their names are `netdata_<component>_<verb>`. They use `Bytes`, `Poll` and the types of the Agent from this crate.
- The contract MUST say which locks the caller may hold.
- A panic never reaches C. The comment at the top of the file MUST say what it does: end the request, end the component, or
  stop the Agent. A component whose data could be half changed stops the Agent.

## To add an area

1. Write the C functions in a `*-rust.c` file beside the C code of the area, and add the file to the build. An area that some
   builds do not have gets a feature of this crate, as `storage` for the stored samples, which need DBengine, and
   `operations` for the limit of PromQL's operations.
2. Declare them in a new file of `src/sys`. Its first line names the C files.
3. Write the module with the safe types, and export them in `src/lib.rs`.
4. Add the proof: the fake and the cases, or the test in the Agent.
5. Add the first user.

## Commands

Run these from `src/crates`:

- Tests: `cargo test --locked -p netdata-agent`. They need no Agent.
- The shared cases in a real Agent, a Debug build with `ENABLE_UNITTESTS`: `netdata -W rustagenttest`. The cases with stored
  samples run in `-W promql-dbengine-storage`.
- Without DBengine: `cargo build --locked -p netdata-agent --no-default-features`.
- Unused code: `cargo build --locked -p netdata-agent`. A development build fails on a declaration that no safe type
  uses. It does not see a public function without a user.
- Lints: `cargo clippy --locked -p netdata-agent --all-targets --features agent-tests`. The rule about `SAFETY` lines
  is a lint of Clippy only.
- The error codes of the `compile_fail` examples: `cargo +nightly test -p netdata-agent --doc`, when a nightly toolchain
  is installed. You MUST NOT install one for this.
