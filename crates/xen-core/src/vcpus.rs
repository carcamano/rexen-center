//! A VM's virtual CPUs — the VM Properties' CPU page
//! (`CPUMemoryEditPage`) and `ChangeVCPUSettingsAction`.
//!
//! **Halted**: the maximum, the number the VM starts with, and the
//! topology (the platform's `cores-per-socket`, a divisor of the maximum
//! that leaves at most 16 sockets).
//!
//! **Running**: only the number in use, only upwards and at most to the
//! VM's maximum, without a restart (`VM.set_VCPUs_number_live`, which
//! also changes the number the VM starts with). It is offered when no
//! server's licence restricts it, the guest is not Windows (the
//! original's `SupportsVcpuHotplug`) and the server lists
//! `changing_VCPUs_live` in the VM's allowed operations, which it does
//! only for a guest that supports it.
//!
//! A VM that could never add vCPUs while running (a Windows guest, or the
//! licence) has one number: the maximum follows it.

use xapi::{Ref, Vm, VmOperations, VmPowerState, VmRecord};

use crate::devices::{self, DeviceRestriction, forbidden};
use crate::model::ConnectionModel;
use crate::objects;

/// `VM.DEFAULT_NUM_VCPUS_ALLOWED`.
pub const DEFAULT_VCPUS_ALLOWED: i64 = 16;
/// `VM.MAX_SOCKETS`: Xen's limit.
pub const MAX_SOCKETS: i64 = 16;
/// The platform key of the topology.
pub const CORES_PER_SOCKET: &str = "cores-per-socket";

/// Why nothing about the vCPUs can be changed now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VcpuBlock {
    /// Neither running nor halted (suspended, paused).
    State,
    /// Running, and a server's licence restricts the change.
    License,
    /// Running, and Windows guests cannot add vCPUs.
    Windows,
    /// Running, and the server does not offer the change (the guest does
    /// not support it, or another operation is running).
    NotOffered,
}

/// What can be changed now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VcpuAccess {
    /// Halted: everything.
    Full,
    /// Running: more vCPUs, up to the maximum.
    Live,
    /// Nothing.
    Blocked(VcpuBlock),
}

/// Whether the VM has vCPU settings to show: not a snapshot, a control
/// domain or a template that came with the server.
pub fn applies(vm: &VmRecord) -> bool {
    !vm.is_a_snapshot && !vm.is_control_domain && !vm.is_default_template
}

/// `VM.SupportsVcpuHotplug`: the maximum and the number in use are two
/// settings.
pub fn supports_hotplug(model: &ConnectionModel, vm: &VmRecord) -> bool {
    !objects::vm_is_windows(model, vm) && !forbidden(model, DeviceRestriction::VcpuHotplug)
}

/// What can be changed on `vm` now.
pub fn access(model: &ConnectionModel, vm: &VmRecord) -> VcpuAccess {
    match vm.power_state {
        VmPowerState::Halted => VcpuAccess::Full,
        VmPowerState::Running => {
            if forbidden(model, DeviceRestriction::VcpuHotplug) {
                VcpuAccess::Blocked(VcpuBlock::License)
            } else if objects::vm_is_windows(model, vm) {
                VcpuAccess::Blocked(VcpuBlock::Windows)
            } else if !vm
                .allowed_operations
                .contains(&VmOperations::ChangingVcpusLive)
            {
                VcpuAccess::Blocked(VcpuBlock::NotOffered)
            } else {
                VcpuAccess::Live
            }
        }
        _ => VcpuAccess::Blocked(VcpuBlock::State),
    }
}

/// `VM.MaxVCPUsAllowed`: the template's `vcpus-max`, else the most any
/// template allows (at least 16); never less than the VM has.
pub fn max_allowed(model: &ConnectionModel, vm: &VmRecord) -> i64 {
    let parse = |v: Option<String>| v.and_then(|v| v.trim().parse::<i64>().ok());
    parse(devices::vm_restriction(model, vm, "vcpus-max"))
        .unwrap_or_else(|| {
            model
                .vms
                .values()
                .filter(|t| t.is_a_template)
                .filter_map(|t| parse(crate::provisioning::recommendation(t, "vcpus-max")))
                .fold(DEFAULT_VCPUS_ALLOWED, i64::max)
        })
        .max(vm.vcpus_max)
        .max(1)
}

/// `VM.GetCoresPerSocket`.
pub fn cores_per_socket(vm: &VmRecord) -> i64 {
    vm.platform
        .get(CORES_PER_SOCKET)
        .and_then(|c| c.trim().parse().ok())
        .filter(|c| *c > 0)
        .unwrap_or(1)
}

/// Cores-per-socket choices for `vcpus` (`CPUTopologyComboBox`): divisors
/// leaving at most 16 sockets.
pub fn topologies(vcpus: i64) -> Vec<i64> {
    let n = vcpus.max(1);
    (1..=n)
        .filter(|c| n % c == 0 && n / c <= MAX_SOCKETS)
        .collect()
}

/// `cores` when it suits `vcpus`, else one socket.
pub fn fit_topology(vcpus: i64, cores: i64) -> i64 {
    if topologies(vcpus).contains(&cores) {
        cores
    } else {
        vcpus.max(1)
    }
}

/// What one VM gets (`ChangeVCPUSettingsAction`, and the topology).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VcpuChange {
    pub vm: Ref<Vm>,
    pub max: i64,
    /// The number it starts with; for a running VM, the number in use.
    pub at_startup: i64,
    /// The new `cores-per-socket`, when it changes.
    pub cores_per_socket: Option<i64>,
    /// The calls it will make, as RBAC permission names.
    pub methods: Vec<&'static str>,
}

impl VcpuChange {
    /// The change that gives `vm` these numbers, or none when it has them.
    pub fn new(r: &Ref<Vm>, vm: &VmRecord, max: i64, at_startup: i64, cores: i64) -> Option<Self> {
        let numbers = max != vm.vcpus_max || at_startup != vm.vcpus_at_startup;
        let topology = cores != cores_per_socket(vm);
        if !numbers && !topology {
            return None;
        }
        let mut methods = Vec::new();
        if vm.power_state == VmPowerState::Running {
            methods.extend(["vm.set_vcpus_number_live", "task.destroy"]);
        } else {
            if numbers {
                methods.extend(["vm.set_vcpus_max", "vm.set_vcpus_at_startup"]);
            }
            if topology {
                methods.push("vm.set_platform");
            }
        }
        Some(Self {
            vm: r.clone(),
            max,
            at_startup,
            cores_per_socket: topology.then_some(cores),
            methods,
        })
    }

    /// Whether a running `vm` can get it: only more vCPUs, up to the
    /// maximum it has.
    pub fn live_ok(&self, vm: &VmRecord) -> bool {
        self.max == vm.vcpus_max
            && self.cores_per_socket.is_none()
            && (vm.vcpus_at_startup..=vm.vcpus_max).contains(&self.at_startup)
    }
}

/// The CPU page's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VcpuEdit {
    pub access: VcpuAccess,
    /// The maximum and the number in use are two settings; else the
    /// maximum follows the number.
    pub hotplug: bool,
    max: i64,
    at_startup: i64,
    cores: i64,
    /// The most the maximum can be.
    limit: i64,
    /// The least the VM can have now (a running VM cannot lose vCPUs).
    floor: i64,
    /// (maximum, number, cores per socket) when it opened.
    original: (i64, i64, i64),
}

impl VcpuEdit {
    /// The page for `vm`, when it has one.
    pub fn new(model: &ConnectionModel, vm: &VmRecord) -> Option<Self> {
        if !applies(vm) {
            return None;
        }
        let access = access(model, vm);
        let max = vm.vcpus_max.max(1);
        let at_startup = vm.vcpus_at_startup.clamp(1, max);
        let cores = cores_per_socket(vm);
        Some(Self {
            access,
            hotplug: supports_hotplug(model, vm),
            max,
            at_startup,
            cores,
            limit: max_allowed(model, vm),
            floor: if access == VcpuAccess::Live {
                at_startup
            } else {
                1
            },
            original: (max, at_startup, cores),
        })
    }

    pub fn max(&self) -> i64 {
        self.max
    }

    pub fn at_startup(&self) -> i64 {
        self.at_startup
    }

    pub fn cores(&self) -> i64 {
        self.cores
    }

    /// The range of the maximum.
    pub fn max_range(&self) -> (i64, i64) {
        (1, self.limit)
    }

    /// The range of the number in use.
    pub fn startup_range(&self) -> (i64, i64) {
        (self.floor, self.max)
    }

    /// The maximum: the number in use follows when it was the maximum or
    /// is above the new one, and the topology is made to fit
    /// (`RefreshCurrentVCpus`).
    pub fn set_max(&mut self, max: i64) {
        if self.access != VcpuAccess::Full {
            return;
        }
        let max = max.clamp(1, self.limit);
        if max == self.max {
            return;
        }
        if !self.hotplug || self.at_startup == self.max || self.at_startup > max {
            self.at_startup = max;
        }
        self.max = max;
        self.cores = fit_topology(max, self.cores);
    }

    /// The number in use.
    pub fn set_at_startup(&mut self, n: i64) {
        if !matches!(self.access, VcpuAccess::Blocked(_)) {
            self.at_startup = n.clamp(self.floor, self.max);
        }
    }

    /// One number for a VM that cannot add vCPUs while running.
    pub fn set_both(&mut self, n: i64) {
        if self.access == VcpuAccess::Full {
            self.set_max(n);
            self.at_startup = self.max;
        }
    }

    /// The cores per socket.
    pub fn set_cores(&mut self, cores: i64) {
        if self.access == VcpuAccess::Full && topologies(self.max).contains(&cores) {
            self.cores = cores;
        }
    }

    /// What OK sends, if anything changed.
    pub fn change(&self, r: &Ref<Vm>, vm: &VmRecord) -> Option<VcpuChange> {
        if matches!(self.access, VcpuAccess::Blocked(_))
            || (self.max, self.at_startup, self.cores) == self.original
        {
            return None;
        }
        VcpuChange::new(r, vm, self.max, self.at_startup, self.cores)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(access: VcpuAccess, hotplug: bool) -> VcpuEdit {
        VcpuEdit {
            access,
            hotplug,
            max: 4,
            at_startup: 2,
            cores: 2,
            limit: 32,
            floor: if access == VcpuAccess::Live { 2 } else { 1 },
            original: (4, 2, 2),
        }
    }

    #[test]
    fn topology_choices() {
        assert_eq!(topologies(4), vec![1, 2, 4]);
        assert_eq!(topologies(32), vec![2, 4, 8, 16, 32]);
        assert_eq!(topologies(17), vec![17]);
        assert_eq!(topologies(0), vec![1]);
        assert_eq!(fit_topology(6, 2), 2);
        assert_eq!(fit_topology(5, 2), 5);
    }

    #[test]
    fn the_number_in_use_follows_the_maximum() {
        let mut e = edit(VcpuAccess::Full, true);
        e.set_max(8);
        assert_eq!((e.max, e.at_startup, e.cores), (8, 2, 2));
        e.set_max(1);
        assert_eq!((e.max, e.at_startup, e.cores), (1, 1, 1));
        // Equal: they move together.
        e.set_max(6);
        assert_eq!((e.max, e.at_startup), (6, 6));
        e.set_max(1000);
        assert_eq!(e.max, 32);
    }

    #[test]
    fn a_running_vm_only_gains_vcpus() {
        let mut e = edit(VcpuAccess::Live, true);
        e.set_max(8);
        e.set_cores(4);
        assert_eq!((e.max, e.cores), (4, 2));
        e.set_at_startup(1);
        assert_eq!(e.at_startup, 2);
        e.set_at_startup(9);
        assert_eq!(e.at_startup, 4);
        let mut e = edit(VcpuAccess::Blocked(VcpuBlock::State), true);
        e.set_at_startup(3);
        assert_eq!(e.at_startup, 2);
    }

    #[test]
    fn one_number_without_hotplug() {
        let mut e = edit(VcpuAccess::Full, false);
        e.set_both(4);
        assert_eq!((e.max, e.at_startup), (4, 4));
        e.set_both(3);
        assert_eq!((e.max, e.at_startup, e.cores), (3, 3, 3));
    }
}
