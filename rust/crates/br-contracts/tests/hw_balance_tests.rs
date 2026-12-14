// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Joint hardware balancer: memory budgets, device load and accuracy trade-offs.

use br_contracts::hw_balance::{
    BalanceDemand, BalanceDevice, BalanceOption, DeviceClass, PlanFit, load_cap, ram_budget_mb,
    ram_budget_now_mb, solve,
};
use br_contracts::performance::PerfMode;

fn dev(id: &str, class: DeviceClass, dedicated_mb: f64) -> BalanceDevice {
    BalanceDevice {
        id: id.to_string(),
        class,
        load_cap: load_cap(class, PerfMode::Normal),
        dedicated_mb,
    }
}

#[allow(clippy::too_many_arguments)]
fn opt(
    kind: &str,
    device: &str,
    precision: &str,
    variant: &str,
    class_rank: i32,
    device_ms: f64,
    ram_mb: f64,
    vram_mb: f64,
) -> BalanceOption {
    BalanceOption {
        kind: kind.to_string(),
        device: device.to_string(),
        precision: Some(precision.to_string()),
        variant: variant.to_string(),
        class_rank,
        device_ms,
        host_cpu_ms: device_ms * 0.05,
        ram_mb,
        vram_mb,
    }
}

fn demand(kind: &str, runs_per_s: f64) -> BalanceDemand {
    BalanceDemand {
        kind: kind.to_string(),
        runs_per_s,
        max_ms: f64::INFINITY,
    }
}

fn picked<'a>(plan: &br_contracts::hw_balance::BalancePlan, options: &'a [BalanceOption], kind: &str) -> &'a BalanceOption {
    &options[plan.pick(kind).expect(kind)]
}

fn igpu_pc() -> Vec<BalanceDevice> {
    vec![dev("CPU", DeviceClass::Cpu, 0.0), dev("GPU.0", DeviceClass::IntegratedGpu, 0.0)]
}

fn optiplex_options() -> Vec<BalanceOption> {
    vec![
        opt("ocr", "CPU", "fp32", "original", 2, 9000.0, 450.0, 0.0),
        opt("ocr", "GPU.0", "fp16", "original", 2, 6000.0, 300.0, 1900.0),
        opt("embedder", "CPU", "int8", "full", 2, 7300.0, 500.0, 0.0),
        opt("embedder", "GPU.0", "fp16", "full", 2, 4000.0, 400.0, 3300.0),
    ]
}

#[test]
fn ram_budget_grows_with_the_pc_and_stays_inside_floor_and_ceiling() {
    let _why = br_testwhy::why!("documented: hardware balancer RAM budget scales with system RAM inside the 600 MB floor and 6144 MB cap (System Capabilities)");
    assert_eq!(600.0, ram_budget_mb(8192.0));
    assert_eq!(2560.0, ram_budget_mb(16384.0));
    assert_eq!(6144.0, ram_budget_mb(32768.0), "Full balancing stops at 6 GB");
    assert_eq!(6144.0, ram_budget_mb(65536.0));
    assert_eq!(600.0, ram_budget_mb(0.0));
}

#[test]
fn ram_budget_now_shrinks_when_free_memory_runs_low() {
    let _why = br_testwhy::why!("documented: live worker RAM budget shrinks to keep 15% free RAM headroom down to the 600 MB floor (System Capabilities)");
    let total = 16384.0;
    assert_eq!(2560.0, ram_budget_now_mb(total, 9000.0, 1000.0));
    let tight = ram_budget_now_mb(total, 2600.0, 1000.0);
    assert!((tight - (1000.0 + 2600.0 - 2457.6)).abs() < 0.01, "{tight}");
    assert_eq!(600.0, ram_budget_now_mb(total, 100.0, 100.0));
}

#[test]
fn slow_cpu_with_plenty_of_ram_moves_work_to_the_igpu() {
    let _why = br_testwhy::why!("documented: hardware load solver offloads models from slow CPU to iGPU when system RAM budget allows (System Capabilities)");
    let options = optiplex_options();
    let demands = [demand("ocr", 0.03), demand("embedder", 0.03)];
    let plan = solve(&igpu_pc(), &demands, &options, ram_budget_mb(65536.0)).unwrap();
    assert_eq!(PlanFit::Fits, plan.fit);
    assert_eq!("GPU.0", picked(&plan, &options, "ocr").device);
    assert_eq!("GPU.0", picked(&plan, &options, "embedder").device);
}

#[test]
fn same_cpu_with_16_gb_keeps_the_worker_inside_its_ram_budget() {
    let _why = br_testwhy::why!("documented: hardware load solver enforces the 16 GB machine RAM cap and avoids placing iGPU models over budget (System Capabilities)");
    let options = optiplex_options();
    let demands = [demand("ocr", 0.03), demand("embedder", 0.03)];
    let budget = ram_budget_mb(16384.0);
    let plan = solve(&igpu_pc(), &demands, &options, budget).unwrap();
    assert_eq!(PlanFit::Fits, plan.fit, "{}", plan.diag_line(&options, budget));
    assert!(plan.ram_mb <= budget, "{}", plan.diag_line(&options, budget));
    assert_eq!("CPU", picked(&plan, &options, "embedder").device);
    assert_eq!("CPU", picked(&plan, &options, "ocr").device, "iGPU OCR plus the embedder is over 2.5 GB");
}

#[test]
fn load_spreads_to_the_cpu_once_the_gpu_is_full() {
    let _why = br_testwhy::why!("documented: hardware load solver enforces per-device duty caps and spreads models across GPU and CPU (System Capabilities)");
    let devices = igpu_pc();
    let options = vec![
        opt("ocr", "CPU", "fp32", "original", 2, 3000.0, 300.0, 0.0),
        opt("ocr", "GPU.0", "fp16", "original", 2, 3000.0, 300.0, 200.0),
        opt("nsfw", "CPU", "fp32", "full", 2, 3000.0, 300.0, 0.0),
        opt("nsfw", "GPU.0", "fp16", "full", 2, 3000.0, 300.0, 200.0),
    ];
    let demands = [demand("ocr", 0.12), demand("nsfw", 0.12)];
    let plan = solve(&devices, &demands, &options, 8000.0).unwrap();
    assert_eq!(PlanFit::Fits, plan.fit);
    assert_ne!(
        picked(&plan, &options, "ocr").device,
        picked(&plan, &options, "nsfw").device,
        "{}",
        plan.diag_line(&options, 8000.0)
    );
}

#[test]
fn accuracy_wins_while_everything_fits() {
    let _why = br_testwhy::why!("documented: hardware load solver prefers higher-accuracy model variants while RAM and duty caps fit (System Capabilities)");
    let devices = vec![dev("CPU", DeviceClass::Cpu, 0.0)];
    let options = vec![
        opt("ocr", "CPU", "int8", "lite", 1, 500.0, 200.0, 0.0),
        opt("ocr", "CPU", "fp32", "original", 2, 2000.0, 400.0, 0.0),
    ];
    let plan = solve(&devices, &[demand("ocr", 0.1)], &options, 2000.0).unwrap();
    assert_eq!("original", picked(&plan, &options, "ocr").variant);
}

#[test]
fn throttled_mode_trades_accuracy_for_less_cpu_load() {
    let _why = br_testwhy::why!("documented: Throttled performance mode lowers CPU duty cap so the solver picks the lighter variant (System Capabilities)");
    let mut devices = vec![dev("CPU", DeviceClass::Cpu, 0.0)];
    devices[0].load_cap = load_cap(DeviceClass::Cpu, PerfMode::Throttled);
    let options = vec![
        opt("ocr", "CPU", "int8", "lite", 1, 500.0, 200.0, 0.0),
        opt("ocr", "CPU", "fp32", "original", 2, 2000.0, 400.0, 0.0),
    ];
    let plan = solve(&devices, &[demand("ocr", 0.15)], &options, 2000.0).unwrap();
    assert_eq!(PlanFit::Fits, plan.fit);
    assert_eq!("lite", picked(&plan, &options, "ocr").variant);
}

#[test]
fn an_overloaded_pc_gets_the_lightest_bottleneck() {
    let _why = br_testwhy::why!("documented: when all options exceed duty caps, solver reports PlanFit::Overloaded and picks the lightest bottleneck (System Capabilities)");
    let devices = vec![dev("CPU", DeviceClass::Cpu, 0.0)];
    let options = vec![
        opt("ocr", "CPU", "int8", "lite", 1, 9000.0, 200.0, 0.0),
        opt("ocr", "CPU", "fp32", "original", 2, 20000.0, 400.0, 0.0),
    ];
    let plan = solve(&devices, &[demand("ocr", 0.2)], &options, 2000.0).unwrap();
    assert_eq!(PlanFit::Overloaded, plan.fit);
    assert_eq!("lite", picked(&plan, &options, "ocr").variant);
}

#[test]
fn nothing_fits_in_ram_then_the_smallest_set_is_used() {
    let _why = br_testwhy::why!("documented: when no model set fits in RAM budget, solver reports PlanFit::OverMemory and picks the smallest set (agents.md 3.5)");
    let devices = vec![dev("CPU", DeviceClass::Cpu, 0.0)];
    let options = vec![
        opt("embedder", "CPU", "fp16", "full", 2, 100.0, 900.0, 0.0),
        opt("embedder", "CPU", "int8", "full", 2, 150.0, 700.0, 0.0),
    ];
    let plan = solve(&devices, &[demand("embedder", 0.1)], &options, 600.0).unwrap();
    assert_eq!(PlanFit::OverMemory, plan.fit);
    assert_eq!("int8", picked(&plan, &options, "embedder").precision.as_deref().unwrap());
}

#[test]
fn discrete_gpu_memory_counts_against_its_own_video_memory_not_ram() {
    let _why = br_testwhy::why!("documented: discrete GPU VRAM counts against the GPU's own dedicated memory limit rather than system RAM budget (System Capabilities)");
    let devices = vec![
        dev("CPU", DeviceClass::Cpu, 0.0),
        dev("DML.0", DeviceClass::DiscreteGpu, 4096.0),
    ];
    let options = vec![
        opt("embedder", "CPU", "int8", "full", 2, 7000.0, 500.0, 0.0),
        opt("embedder", "DML.0", "fp16", "full", 2, 300.0, 150.0, 3000.0),
    ];
    let plan = solve(&devices, &[demand("embedder", 0.1)], &options, 600.0).unwrap();
    assert_eq!(PlanFit::Fits, plan.fit, "{}", plan.diag_line(&options, 600.0));
    assert_eq!("DML.0", picked(&plan, &options, "embedder").device);
    assert_eq!(150.0, plan.ram_mb);

    let small = vec![dev("CPU", DeviceClass::Cpu, 0.0), dev("DML.0", DeviceClass::DiscreteGpu, 2048.0)];
    let plan = solve(&small, &[demand("embedder", 0.1)], &options, 600.0).unwrap();
    assert_eq!("CPU", picked(&plan, &options, "embedder").device);
}

#[test]
fn many_models_and_devices_stay_within_the_combination_limit() {
    let _why = br_testwhy::why!("documented: hardware load solver enforces its combination search limit across 5 model kinds and multiple devices (System Capabilities)");
    let devices = vec![
        dev("CPU", DeviceClass::Cpu, 0.0),
        dev("GPU.0", DeviceClass::IntegratedGpu, 0.0),
        dev("NPU", DeviceClass::Npu, 0.0),
        dev("DML.0", DeviceClass::DiscreteGpu, 8192.0),
    ];
    let mut options = Vec::new();
    let kinds = ["ocr", "embedder", "nsfw", "ner", "whisper"];
    for k in kinds {
        for (d, _) in [("CPU", 0), ("GPU.0", 1), ("NPU", 2), ("DML.0", 3)] {
            for (p, rank) in [("fp32", 2), ("fp16", 2), ("int8", 2)] {
                for v in 0..5 {
                    options.push(opt(k, d, p, &format!("v{v}"), rank + v, 100.0 + v as f64 * 37.0 + rank as f64, 100.0 + v as f64 * 11.0, 50.0));
                }
            }
        }
    }
    let demands: Vec<BalanceDemand> = kinds.iter().map(|k| demand(k, 0.1)).collect();
    let plan = solve(&devices, &demands, &options, 12288.0).unwrap();
    assert_eq!(kinds.len(), plan.picks.len());
}

#[test]
fn while_everything_fits_the_cpu_is_kept_free() {
    let _why = br_testwhy::why!("documented: when all models fit within RAM and duty caps, solver prefers accelerators to keep CPU free (System Capabilities)");
    let devices = igpu_pc();
    let options = vec![
        opt("ocr", "CPU", "fp32", "original", 2, 1000.0, 300.0, 0.0),
        opt("ocr", "GPU.0", "fp16", "original", 2, 1500.0, 300.0, 200.0),
        opt("nsfw", "CPU", "fp32", "full", 2, 1000.0, 300.0, 0.0),
        opt("nsfw", "GPU.0", "fp16", "full", 2, 1500.0, 300.0, 200.0),
    ];
    let demands = [demand("ocr", 0.1), demand("nsfw", 0.1)];
    let plan = solve(&devices, &demands, &options, 8000.0).unwrap();
    assert_eq!("GPU.0", picked(&plan, &options, "ocr").device);
    assert_eq!("GPU.0", picked(&plan, &options, "nsfw").device);
}
