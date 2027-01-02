# Plans, designs and research

What was planned, why it was decided so, and what is planned next. Plans are working papers: they are not rewritten when the program changes. How it works today is in [system](../../system/SUMMARY.md), what each version brought is in the [archive](../archive/SUMMARY.md).

## Plans by version

| Plan | State and content |
|---|---|
| [v1.1.0-plan](v1.1.0-plan.md) | Future. Linux version and the protected installation with a vault service |
| [v1.0.0-plan](v1.0.0-plan.md) | Next. What must hold before 1.0.0 |
| [v0.8.0-plan](v0.8.0-plan.md) | In work. Features, fixes, open points and hand checks of 0.8.0 |
| [v0.7.2-plan](v0.7.2-plan.md) | In work. Critical fixes only, first real use of the emergency update |
| [v0.7.1-plan](v0.7.1-plan.md) | Released 2026-12-28. Fixes and optimizations after sweeps 21 to 23 |
| [v0.7.0-plan](v0.7.0-plan.md) | Released. New Setup, Home page, Recall Gate triggers and integrations, hand checks |
| [v0.6.1-plan](v0.6.1-plan.md) | Released. Fixes after 0.6.0 and the Recall Gate editor |
| [v0.6.0-plan](v0.6.0-plan.md) | Released. Recall Gate, bug sweeps 17 and 18 |
| [v0.5.3-plan](v0.5.3-plan.md) | Released. Sweep 17, processor use of the agent |
| [v0.5.2-plan](v0.5.2-plan.md) | Released. Parallel lanes of the worker, reports from testers |
| [v0.5.1-plan](v0.5.1-plan.md) | Released. AMD graphics faults reported on 0.5.0 |
| [v0.5.0-plan](v0.5.0-plan.md) | Released. AMD support and the full code read; contains 0.4.6, 0.4.7 and 0.4.8 |
| [v0.4.8-plan](v0.4.8-plan.md) | Went into 0.5.0. AMD Ryzen AI processors |
| [v0.4.7-plan](v0.4.7-plan.md) | Went into 0.5.0. Consolidation |
| [v0.4.6-plan](v0.4.6-plan.md) | Went into 0.5.0. Memory research, pause |
| [v0.4.5-plan](v0.4.5-plan.md) | Released in three parts. Own models |
| [v0.4.5-pqc-plan](v0.4.5-pqc-plan.md) | Released. Post-quantum protection of keys and signatures |
| [v0.4.5-vi-ocr-plan](v0.4.5-vi-ocr-plan.md) | Released. Own text recognition for Vietnamese |
| [v0.4.4-plan](v0.4.4-plan.md) | Released. Lock, several monitors, set sizes |
| [v0.4.2-plan](v0.4.2-plan.md) | Released. OS Integrity, Lite edition |
| [v0.4-plan](v0.4-plan.md) | Released. Interface in Rust (GPUI), sweeps 1 to 9 |
| [v0.2-plan](v0.2-plan.md) | Finished. Storage, privacy and speech after the first build |

## Designs

| Plan | State and content |
|---|---|
| [design](design.md) | The first design, before any code (2026-11-10) |
| [v1-design](v1-design.md) | The build spec that followed from it: protocols and setting keys of the first versions |
| [rust-port](rust-port.md) | How everything moved from C# to Rust (0.3.0), step by step |
| [recall-gate-design](recall-gate-design.md) | Technical design of Recall Gate (0.6.0) |
| [vbs-enclave-plan](vbs-enclave-plan.md) | Future, 1.0 or later. Keys in a VBS enclave; needs a signing service that is not available yet |

## Research and measurements

| Report | State and content |
|---|---|
| [research](research/research.md) | Research for the first version: models, storage, encryption, capture |
| [linux-port-1.1.0](research/linux-port-1.1.0.md) | Future. What a Linux version would need |
| [gpui-spike-report](research/gpui-spike-report.md) | Test of GPUI before the interface moved to it |
| [ocr-lite-vs-full-2026-12-09](research/ocr-lite-vs-full-2026-12-09.md) | Text recognition: Lite against the full model |
| [Optiplex-soak-test-1](research/Optiplex-soak-test-1.md) | Long run on a slow test PC |
| [ci-dry-run-report](research/ci-dry-run-report.md) | First dry run of the release pipeline |

The training of the own models is in [Models](../../Models/SUMMARY.md).

When a version is released, its plan stays here and the version gets a page in the archive. A new plan is named `vX.Y.Z-plan.md`.
