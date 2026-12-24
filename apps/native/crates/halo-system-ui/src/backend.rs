use std::sync::Arc;

use halo_system::{
    local_services::{
        LocalServiceControlRequest, LocalServiceControlResult, LocalServiceHttpSnapshot,
        LocalServiceOwnerTarget, LocalServicesControlState, LocalServicesSnapshot,
        control_local_service, control_local_service_with_dispatch_guard,
        local_service_http_evidence, local_services,
    },
    runtime_usage::{RuntimeUsageSnapshot, RuntimeUsageState, RuntimeUsageTarget, runtime_usage},
    usage::{UsageProvider, UsageSnapshot, fetch_usage},
};

/// Job inputs and outputs own their data. Implementations run off the main thread.
/// Services inventory and control are serialized by the panel controller.
pub trait SystemBackend: Send + Sync + 'static {
    fn runtime(&self, targets: Vec<RuntimeUsageTarget>) -> Vec<RuntimeUsageSnapshot>;
    fn services(&self, owners: Vec<LocalServiceOwnerTarget>) -> LocalServicesSnapshot;
    fn http_evidence(&self) -> LocalServiceHttpSnapshot;
    fn usage(&self, provider: UsageProvider) -> Result<UsageSnapshot, String>;
    fn ai_stats(
        &self,
        range: halo_system::ai_stats::StatsRange,
    ) -> halo_system::ai_stats::LocalAiStats {
        halo_system::ai_stats::read_local_ai_stats(range)
    }
    fn control(&self, request: LocalServiceControlRequest) -> LocalServiceControlResult;
    /// Capture any host authorization on the main thread when the user confirms.
    /// The returned job performs the control on a worker.
    fn prepare_control(
        self: Arc<Self>,
        request: LocalServiceControlRequest,
    ) -> Box<dyn FnOnce() -> LocalServiceControlResult + Send> {
        Box::new(move || self.control(request))
    }
    fn open(&self, url: &str) -> Result<(), String>;
}

pub struct NativeBackend {
    runtime: RuntimeUsageState,
    services: LocalServicesControlState,
}

impl NativeBackend {
    pub fn new(bridge_port: u16) -> Self {
        Self {
            runtime: RuntimeUsageState::default(),
            services: LocalServicesControlState::with_bridge_port(bridge_port),
        }
    }

    pub fn control_with_dispatch_guard<G>(
        &self,
        request: LocalServiceControlRequest,
        acquire_dispatch_guard: impl FnOnce() -> Option<G>,
    ) -> LocalServiceControlResult {
        control_local_service_with_dispatch_guard(request, &self.services, acquire_dispatch_guard)
    }
}

impl SystemBackend for NativeBackend {
    fn runtime(&self, targets: Vec<RuntimeUsageTarget>) -> Vec<RuntimeUsageSnapshot> {
        runtime_usage(targets, &self.runtime)
    }

    fn services(&self, owners: Vec<LocalServiceOwnerTarget>) -> LocalServicesSnapshot {
        local_services(Some(owners), &self.services)
    }

    fn http_evidence(&self) -> LocalServiceHttpSnapshot {
        local_service_http_evidence()
    }

    fn usage(&self, provider: UsageProvider) -> Result<UsageSnapshot, String> {
        fetch_usage(provider)
    }

    fn control(&self, request: LocalServiceControlRequest) -> LocalServiceControlResult {
        control_local_service(request, &self.services)
    }

    fn open(&self, url: &str) -> Result<(), String> {
        halo_system::open_external_url(url)
    }
}
