// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

use crate::inference::{DeviceInfo, DeviceKind};

pub struct NsfwDevicePlan;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NsfwSlot {
    Npu,
    IntegratedGpu,
    DiscreteGpu,
    Cpu,
}

impl NsfwDevicePlan {
    pub fn cpu_first(order: &mut [DeviceInfo]) {
        order.sort_by_key(|d| d.kind != DeviceKind::Cpu);
    }

    pub fn integrated_gpu_after_cpu(order: &mut [DeviceInfo]) {
        order.sort_by_key(|d| match d.kind {
            DeviceKind::Gpu if d.integrated == Some(true) => 2,
            DeviceKind::Cpu => 1,
            _ => 0,
        });
    }

    pub const VALUES: [&'static str; 5] = ["auto", "npu", "igpu", "gpu", "cpu"];

    pub fn slot_of(d: &DeviceInfo) -> Option<NsfwSlot> {
        match d.kind {
            DeviceKind::Npu if d.ep == "OpenVINO" => Some(NsfwSlot::Npu),
            DeviceKind::Gpu if d.ep == "OpenVINO" && d.integrated == Some(true) => {
                Some(NsfwSlot::IntegratedGpu)
            }
            DeviceKind::Gpu if d.ep == "DirectML" => Some(NsfwSlot::DiscreteGpu),
            DeviceKind::Cpu if d.ep == "CPU" => Some(NsfwSlot::Cpu),
            _ => None,
        }
    }

    pub fn slots(setting: &str) -> &'static [NsfwSlot] {
        match setting {
            "npu" => &[NsfwSlot::Npu, NsfwSlot::Cpu],
            "igpu" => &[NsfwSlot::IntegratedGpu, NsfwSlot::Cpu],
            "gpu" => &[NsfwSlot::DiscreteGpu, NsfwSlot::Cpu],
            "cpu" => &[NsfwSlot::Cpu],
            _ => &[
                NsfwSlot::Npu,
                NsfwSlot::IntegratedGpu,
                NsfwSlot::DiscreteGpu,
                NsfwSlot::Cpu,
            ],
        }
    }

    pub fn experimental_kinds(setting: &str) -> &'static [DeviceKind] {
        match setting {
            "npu" => &[DeviceKind::Npu],
            "igpu" | "gpu" => &[DeviceKind::Gpu],
            "cpu" => &[],
            _ => &[DeviceKind::Npu, DeviceKind::Gpu],
        }
    }

    pub fn order(setting: &str, available: &[DeviceInfo]) -> Vec<DeviceInfo> {
        let mut list = Vec::new();
        for &slot in Self::slots(setting) {
            if slot == NsfwSlot::Cpu {
                for &kind in Self::experimental_kinds(setting) {
                    list.extend(
                        available
                            .iter()
                            .filter(|d| d.is_experimental() && d.kind == kind)
                            .cloned(),
                    );
                }
            }
            if let Some(dev) = available.iter().find(|d| Self::slot_of(d) == Some(slot)) {
                list.push(dev.clone());
            }
        }
        list
    }

    pub fn label(d: &DeviceInfo) -> String {
        if d.is_experimental() {
            return d.name.clone();
        }
        match Self::slot_of(d) {
            Some(NsfwSlot::Npu) => "NPU".to_string(),
            Some(NsfwSlot::IntegratedGpu) => "iGPU".to_string(),
            Some(NsfwSlot::DiscreteGpu) => format!("GPU ({})", d.name),
            _ => "CPU".to_string(),
        }
    }
}
