//! MACHINE + PROCESSES · BTOP + NVTOP: cpu/mem/disks(df, btrfs dedupe)/net/
//! ping/battery/gpus (`nvidia-smi`, `parseGpuLines`)/gpu procs/temps/uptime/
//! external ip (15 min cache)/top procs (CPU% from `prev.procTicks`)/
//! cpuDetail (per-thread %, MHz, temps, fans, volts, board temps, RAPL).

use infomarchy_core::MachineStats;

use crate::context::CollectContext;

/// Rate baselines carried between ticks (persisted in `prev-<id>.json`).
#[derive(Debug, Default, Clone)]
pub struct MachineState {
    pub prev: infomarchy_core::machine::PrevState,
}

pub async fn collect_machine(ctx: &CollectContext, state: &mut MachineState) -> MachineStats {
    let _ = (ctx, state);
    MachineStats::default()
}
