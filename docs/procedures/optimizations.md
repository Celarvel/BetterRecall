# Optimizations

A change that should make BetterRecall faster or smaller stays only if a measurement shows it. This page says how to measure.

## The rule

- Every optimization needs numbers from before and after, taken under equal conditions.
- Slower: take it out again.
- No measurable gain: take it out again too. It is new code with new risk and no benefit.
- Tests and bug sweeps don't show a gain. They only show that nothing broke.

An optimization that also removes a duplicate may stay without a gain if it is not slower. Then the changelog lists it as a cleanup, not as an improvement.

## Measure

1. **Write down what should get better** before you change anything: time, memory, disk, download size, processor use. Name the case, such as "opening a store with 100,000 captures".
2. **Keep the benchmark in the repository** so that others can repeat it. Benchmarks that take long are tests marked `#[ignore]`, such as `rust/crates/br-core/tests/store_bench.rs`:

   ```powershell
   cd rust
   cargo test -p br-core --release --test store_bench -- --ignored --nocapture
   ```

3. **Equal conditions:** same PC, same power plan and power source, same release build settings, same data, nothing else running. Development builds give useless numbers.
4. **Alternate** old and new: old, new, old, new. A PC that gets warmer or a filled cache then hits both.
5. Take at least 5 runs of each. The numbers for 0.8.0 are the median of 7. Report the median and the spread.
6. If the difference is not larger than the spread, there is no measurable gain.
7. **Look for the price.** A faster search can cost a slower write, more memory or a longer first start. Measure what could get worse too.
8. Measure on a slow PC as well when the change is about slow PCs. The project uses a PC with an i5-7500 and its built-in graphics.

For long runs there are `Scripts/perf/br_soak.ps1` (records processor use and memory twice a second), `Scripts/perf/soak_graph.py` (makes graphs of it) and `Scripts/perf/capture_load.py` (makes the screens change).

## Report

One row per change in the changelog of the version:

| ID | Commit | Measured | Before | After | Price |
|---|---|---|---|---|---|
| finding | hash | what, with the amount of data | median | median | what got worse, or none |

Name the two commits, the PC class and the number of runs. If a change has a large gain and a small price, the maintainer decides, and both numbers are in the changelog. If nothing could be measured, write that instead of a guess.

After the bug sweeps of a version, compare it with the version before. What is still slower is taken out.

## Limits

- The result must stay the same: same order, same rounding, same errors. A review compares old and new, input by input.
- Privacy checks and the wiping of memory are not a place to save time.
- Optimizations go into the next minor version, not into a version that is being finished ([branches-and-versions.md](branches-and-versions.md)).
