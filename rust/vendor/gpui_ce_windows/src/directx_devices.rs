use anyhow::{Context, Result};
use gpui_util::ResultExt;
use itertools::Itertools;
use windows::Win32::{
    Foundation::{HMODULE, LUID},
    Graphics::{
        Direct3D::{
            D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_11_0,
            D3D_FEATURE_LEVEL_11_1,
        },
        Direct3D11::{
            D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_DEBUG, D3D11_SDK_VERSION,
            D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
        },
        Dxgi::{
            CreateDXGIFactory2, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_CREATE_FACTORY_DEBUG, DXGI_CREATE_FACTORY_FLAGS,
            DXGI_ERROR_NOT_FOUND, IDXGIAdapter1, IDXGIFactory4, IDXGIFactory6,
        },
    },
};
use windows::core::Interface;

pub(crate) fn try_to_recover_from_device_lost<T>(mut f: impl FnMut() -> Result<T>) -> Result<T> {
    (0..5)
        .map(|i| {
            if i > 0 {
                // Add a small delay before retrying
                std::thread::sleep(std::time::Duration::from_millis(100 + i * 10));
            }
            f()
        })
        .find_or_last(Result::is_ok)
        .unwrap()
        .context("DirectXRenderer failed to recover from lost device after multiple attempts")
}

#[derive(Clone)]
pub(crate) struct DirectXDevices {
    pub(crate) adapter: IDXGIAdapter1,
    pub(crate) dxgi_factory: IDXGIFactory6,
    pub(crate) device: ID3D11Device,
    pub(crate) device_context: ID3D11DeviceContext,
    /// Adapters on which no window could be opened. They stay skipped when the devices are created
    /// again after a device loss.
    unusable: Vec<AdapterId>,
}

/// Adapter changes allowed while one window opens; more than any PC has adapters.
pub(crate) const MAX_ADAPTER_CHANGES: usize = 16;

/// Answer of a window that could not use the new device after a loss.
pub(crate) const DEVICE_LOST_FAILED: isize = 1;

/// Time the system needs to recover from a lost device.
pub(crate) const DEVICE_LOST_WAIT: std::time::Duration = std::time::Duration::from_millis(350);

type AdapterId = (i32, u32);

fn is_software(flags: u32) -> bool {
    flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0
}

fn adapter_id(luid: LUID) -> AdapterId {
    (luid.HighPart, luid.LowPart)
}

/// The context of every error that comes from creating the renderer of a window.
#[derive(Debug)]
pub(crate) struct RendererCreationError;

impl std::fmt::Display for RendererCreationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Creating DirectX renderer")
    }
}

/// Creates a device on the first adapter that is not in `unusable` and accepts one. `adapters` is
/// only advanced when an adapter fails, so a working first adapter costs nothing extra.
fn first_usable<A, D>(
    adapters: impl Iterator<Item = (AdapterId, A)>,
    unusable: &[AdapterId],
    mut create: impl FnMut(A) -> Result<D>,
) -> Option<D> {
    adapters
        .filter(|(id, _)| !unusable.contains(id))
        .find_map(|(_, adapter)| create(adapter).ok())
}

impl DirectXDevices {
    /// Devices on the first adapter that works, in the order of Windows, else on its software
    /// renderer (WARP).
    pub(crate) fn new() -> Result<Self> {
        Self::create(Vec::new(), true)
    }

    /// New devices after a loss of `self`. They draw in software only with `allow_warp`, or when
    /// `self` did.
    pub(crate) fn recreate(&self, allow_warp: bool) -> Result<Self> {
        let was_software =
            unsafe { self.adapter.GetDesc1() }.is_ok_and(|desc| is_software(desc.Flags));
        Self::create(self.unusable.clone(), allow_warp || was_software)
    }

    /// New devices when the device was removed (a driver restart) while the first window opened.
    pub(crate) fn retry_after_removal(&self, error: &anyhow::Error) -> Result<Self> {
        log::warn!(
            "{} was removed while the window opened, trying it once more: {error:#}",
            adapter_name(&self.adapter)
        );
        std::thread::sleep(DEVICE_LOST_WAIT);
        self.recreate(true)
    }

    /// Devices on another adapter, after no window could be opened on `self`.
    pub(crate) fn next_after(&self, error: &anyhow::Error) -> Result<Self> {
        let desc = unsafe { self.adapter.GetDesc1() }?;
        log::warn!(
            "no window on {}, trying the next adapter: {error:#}",
            adapter_name(&self.adapter)
        );
        let mut unusable = self.unusable.clone();
        unusable.push(adapter_id(desc.AdapterLuid));
        Self::create(unusable, true)
    }

    fn create(unusable: Vec<AdapterId>, allow_warp: bool) -> Result<Self> {
        let debug_layer_available = check_debug_layer_available();
        let dxgi_factory =
            get_dxgi_factory(debug_layer_available).context("Creating DXGI factory")?;
        let (adapter, device, device_context, feature_level) =
            get_adapter(&dxgi_factory, debug_layer_available, &unusable, allow_warp)
                .context("Getting DXGI adapter")?;
        let level = match feature_level {
            D3D_FEATURE_LEVEL_11_1 => "11.1",
            D3D_FEATURE_LEVEL_11_0 => "11.0",
            _ => unreachable!(),
        };
        log::info!("using {} (Direct3D {level})", adapter_name(&adapter));

        Ok(Self {
            adapter,
            dxgi_factory,
            device,
            device_context,
            unusable,
        })
    }
}

#[inline]
fn check_debug_layer_available() -> bool {
    #[cfg(debug_assertions)]
    {
        use windows::Win32::Graphics::Dxgi::{DXGIGetDebugInterface1, IDXGIInfoQueue};

        unsafe { DXGIGetDebugInterface1::<IDXGIInfoQueue>(0) }
            .log_err()
            .is_some()
    }
    #[cfg(not(debug_assertions))]
    {
        false
    }
}

#[inline]
fn get_dxgi_factory(debug_layer_available: bool) -> Result<IDXGIFactory6> {
    let factory_flag = if debug_layer_available {
        DXGI_CREATE_FACTORY_DEBUG
    } else {
        #[cfg(debug_assertions)]
        log::warn!(
            "Failed to get DXGI debug interface. DirectX debugging features will be disabled."
        );
        DXGI_CREATE_FACTORY_FLAGS::default()
    };
    unsafe { Ok(CreateDXGIFactory2(factory_flag)?) }
}

#[inline]
fn get_adapter(
    dxgi_factory: &IDXGIFactory6,
    debug_layer_available: bool,
    unusable: &[AdapterId],
    allow_warp: bool,
) -> Result<(
    IDXGIAdapter1,
    ID3D11Device,
    ID3D11DeviceContext,
    D3D_FEATURE_LEVEL,
)> {
    let hardware = (0..).map_while(|adapter_index| {
        match unsafe { dxgi_factory.EnumAdapters(adapter_index) } {
            Ok(adapter) => adapter.cast::<IDXGIAdapter1>().log_err(),
            Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => None,
            Err(error) => {
                log::warn!("listing the adapters stopped at {adapter_index}: {error}");
                None
            }
        }
    });
    let warp = std::iter::once(())
        .filter(|()| allow_warp)
        .filter_map(|()| {
            get_warp_adapter(dxgi_factory)
                .inspect_err(|error| log::warn!("no software renderer (WARP): {error:#}"))
                .ok()
        });
    let adapters = hardware.chain(warp).filter_map(|adapter| {
        let desc = unsafe { adapter.GetDesc1() }.log_err()?;
        // Windows lists its software renderer as the last adapter as well.
        if is_software(desc.Flags) && !allow_warp {
            return None;
        }
        Some((adapter_id(desc.AdapterLuid), adapter))
    });
    first_usable(adapters, unusable, |adapter| {
        // Check to see whether the adapter supports Direct3D 11 and create
        // the device if it does.
        let mut context: Option<ID3D11DeviceContext> = None;
        let mut feature_level = D3D_FEATURE_LEVEL::default();
        let device = get_device(
            &adapter,
            Some(&mut context),
            Some(&mut feature_level),
            debug_layer_available,
        )
        .inspect_err(|error| {
            log::warn!("no Direct3D 11 device on {}: {error:#}", adapter_name(&adapter))
        })?;
        let context = context.context("D3D11CreateDevice returned no device context")?;
        Ok((adapter, device, context, feature_level))
    })
    .context("No compatible Direct3D 11 adapter found")
}

fn get_warp_adapter(dxgi_factory: &IDXGIFactory6) -> Result<IDXGIAdapter1> {
    let factory: IDXGIFactory4 = dxgi_factory.cast()?;
    Ok(unsafe { factory.EnumWarpAdapter() }?)
}

fn adapter_name(adapter: &IDXGIAdapter1) -> String {
    match unsafe { adapter.GetDesc1() } {
        Ok(desc) => String::from_utf16_lossy(&desc.Description)
            .trim_matches(char::from(0))
            .trim()
            .to_string(),
        Err(error) => format!("an unnamed adapter ({error})"),
    }
}

#[inline]
fn get_device(
    adapter: &IDXGIAdapter1,
    context: Option<*mut Option<ID3D11DeviceContext>>,
    feature_level: Option<*mut D3D_FEATURE_LEVEL>,
    debug_layer_available: bool,
) -> Result<ID3D11Device> {
    let mut device: Option<ID3D11Device> = None;
    let device_flags = if debug_layer_available {
        D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_DEBUG
    } else {
        D3D11_CREATE_DEVICE_BGRA_SUPPORT
    };
    unsafe {
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            device_flags,
            // The generated shader corpus is Shader Model 5.0. Restrict device creation to
            // feature levels that can execute it instead of accepting FL10.1 and failing later
            // while constructing the renderer's first pipeline.
            Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            feature_level,
            context,
        )?;
    }
    let device = device.context("D3D11CreateDevice returned no device")?;
    // FL11.0/11.1 guarantees the compute/raw-buffer capabilities required by the SM5 DXBC
    // artifacts, so no legacy D3D10.x optional-feature probe is needed here.
    Ok(device)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_adapter_is_used_without_looking_at_the_others() {
        let mut seen = Vec::new();
        let adapters = [((0, 1), "first"), ((0, 2), "second")]
            .into_iter()
            .inspect(|(_, name)| seen.push(*name));
        assert_eq!(first_usable(adapters, &[], Ok), Some("first"));
        assert_eq!(
            seen,
            ["first"],
            "D-6: a working first adapter must not cost start time for the others"
        );
    }

    #[test]
    fn failed_and_unusable_adapters_are_passed_over_in_order() {
        let adapters = || [((0, 1), "first"), ((0, 2), "second"), ((0, 3), "warp")].into_iter();
        let fail_second = |name: &'static str| {
            anyhow::ensure!(name != "second", "no device");
            Ok(name)
        };
        assert_eq!(
            first_usable(adapters(), &[(0, 1)], fail_second),
            Some("warp"),
            "D-6: the window did not start when the first adapter failed although others work"
        );
        assert_eq!(
            first_usable(adapters(), &[(0, 1), (0, 2), (0, 3)], fail_second),
            None
        );
    }

    #[test]
    fn devices_move_to_another_adapter_and_end_at_warp() -> Result<()> {
        let mut devices = DirectXDevices::new()?;
        let mut tried = Vec::new();
        for _ in 0..MAX_ADAPTER_CHANGES {
            let id = adapter_id(unsafe { devices.adapter.GetDesc1() }?.AdapterLuid);
            assert!(!tried.contains(&id), "D-6: the same adapter came back: {id:?}");
            tried.push(id);
            let again = devices.recreate(true)?;
            assert_eq!(
                adapter_id(unsafe { again.adapter.GetDesc1() }?.AdapterLuid),
                id,
                "D-6: a device loss must not bring an adapter back that cannot show a window"
            );
            match devices.next_after(&anyhow::anyhow!("test")) {
                Ok(next) => devices = next,
                Err(_) => return Ok(()),
            }
        }
        anyhow::bail!("D-6: changing the adapter never ended, tried {tried:?}")
    }
}
