# Interrupt a real segment merge

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Run this named opt-in integration test on Unix from the workspace root.

```sh
cargo test --locked -p rustsearch-core --test merge_crash -- --ignored --exact recover_interrupted_merge
```

Check that the test runner reports one passed test. The [test](../core/tests/merge_crash.rs)
starts only its own child processes and uses a fresh temporary index for each
case. The second case terminates the child with SIGKILL. No running service,
network access or production data is required.

## Why this catches an active merge

RustSearch commits two batches and closes its writer. The child opens the
same on-disk index and explicitly asks Tantivy to merge both committed
segment IDs. No other writes run in the child.

A test-only directory adapter delegates to the real memory-mapped directory.
Tantivy 0.26.2's `IndexMerger::write` writes field norms, reopens them for
reading and then writes postings. The adapter pauses inside the first
successful read opening of a new segment's `.fieldnorm` file. Existing
files cannot trigger the pause. Recheck this sequence when updating Tantivy.

The child signals the new segment ID and waits on a pipe. The parent checks
the nonempty file, excludes both input IDs and requires unchanged commit
metadata. The signal establishes progress. The 30-second deadline per child
only bounds the wait. Missing the pause fails the test.

1. The control releases the pipe. The child must exit successfully and the
   committed index must contain exactly the observed output segment.
2. In a separate run, the parent kills the blocked child and checks the exit
   signal. The previous `meta.json` must remain byte-for-byte unchanged.

## Recovery checks and scope

The initial eight documents receive one replacement, one deletion and two
additions. In both runs RustSearch reopens the index, compares all nine live
sources, versions, sequence numbers and primary terms, checks the deleted
ID is absent and verifies the live count and a text search. Another
versioned replacement must consume the next revision. The test reopens the
index once more and repeats those checks.

This covers a process interruption inside an explicit merge of confirmed
core writes. It does not test the automatic scheduler, concurrent ingestion,
every possible interruption point, cleanup of orphan files or power loss.
For HTTP writes and dynamic schema changes, see the separate
[publication probes](commit-crash.md).

## Interrupt an automatic merge during a write

On Unix, run the opt-in [automatic probe](../core/src/durability/automatic.rs).

```sh
cargo test --locked -p rustsearch-core --lib -- --ignored --exact durability::automatic::concurrent_commit_during_automatic_merge
```

Check for one passing test. A private child uses the ordinary RustSearch
writer with Tantivy 0.26.2's default merge policy. Eight separate commits
trigger a merge. A test directory adapter pauses a merge worker reading an
output fieldnorm file absent from the committed segment list. The child
then commits a ninth document and reports its revision before the parent
can release or terminate it. The parent verifies nine committed segments
and the unpublished output ID before proceeding.

- Control releases the worker and checks the merged output alongside the
  ninth segment.
- A separate run kills the process while the worker is paused. The manifest
  must remain byte-identical to the one after the ninth commit.
- Both runs reopen the index, verify every live source, primary term,
  sequence number and version, commit one more write and reopen again.

This probe depends on the default eight-segment threshold, worker name
and fieldnorm ordering. Recheck them on Tantivy upgrades. A missed pause
fails the test. This covers one automatic merge overlapping an insertion
and process loss. It does not simulate power loss or a distributed writer.
