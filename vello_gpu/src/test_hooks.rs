// Copyright 2026 the Vello Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Lets a test decide what a device answers. Not a stable API.

extern crate std;

use alloc::boxed::Box;
use core::cell::RefCell;
use core::fmt;
use core::marker::PhantomData;
use wgpu::{AdapterInfo, Backend, Device, DeviceType, Extent3d, Texture, TextureDescriptor};

std::thread_local! {
    static REFUSAL: RefCell<Option<Refusal>> = const { RefCell::new(None) };
}

type Refuse = Box<dyn FnMut(&str, u32, u32) -> bool>;

struct Refusal {
    refuse: Refuse,
    answer_late: bool,
}

/// While it lives, devices have no memory for some of the textures that renderers make on this
/// thread: the intermediate textures and the textures of packed scene data.
///
/// For a refused texture, wgpu is asked for one that is larger than the memory of any device. So
/// the error, and the texture that comes with it, are wgpu's own.
///
/// Set [`MemoryBudgetThresholds::for_resource_creation`](wgpu::MemoryBudgetThresholds) on the
/// instance: wgpu's D3D12 and Vulkan backends then refuse that texture before they ask the driver.
/// The other backends ask the driver for that much memory, so this must not be used on them; see
/// [`is_safe_on`](Self::is_safe_on).
pub struct TextureRefusal {
    /// It stands for this thread's state.
    _not_send: PhantomData<*const ()>,
}

impl TextureRefusal {
    /// Whether wgpu refuses a texture that is too large without asking the driver on this adapter.
    ///
    /// On D3D12 and Vulkan, wgpu compares the texture with the memory budget first. Where Vulkan
    /// has no budget, wgpu's allocator refuses what is larger than the memory heap. So the driver
    /// is asked only on a device that has at least as much memory as the texture needs, which is
    /// 256 GiB with wgpu's default limits. Software adapters are left out because some allocate
    /// more than there is.
    pub fn is_safe_on(adapter: &AdapterInfo) -> bool {
        matches!(adapter.backend, Backend::Dx12 | Backend::Vulkan)
            && adapter.device_type != DeviceType::Cpu
    }

    /// Refuses the textures for which `refuse` returns `true`, given their label, width and height.
    /// It is called for each texture, so it can count them too.
    pub fn new(refuse: impl FnMut(&str, u32, u32) -> bool + 'static) -> Self {
        Self::set(refuse, false)
    }

    /// Like [`new`](Self::new), but the renderer hears of a refused intermediate texture only at
    /// its next render, as on the browser's WebGPU backend.
    pub fn answered_late(refuse: impl FnMut(&str, u32, u32) -> bool + 'static) -> Self {
        Self::set(refuse, true)
    }

    fn set(refuse: impl FnMut(&str, u32, u32) -> bool + 'static, answer_late: bool) -> Self {
        let previous = REFUSAL.replace(Some(Refusal {
            refuse: Box::new(refuse),
            answer_late,
        }));
        assert!(
            previous.is_none(),
            "a thread has one `TextureRefusal` at a time"
        );
        Self {
            _not_send: PhantomData,
        }
    }
}

impl Drop for TextureRefusal {
    fn drop(&mut self) {
        REFUSAL.set(None);
    }
}

impl fmt::Debug for TextureRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TextureRefusal").finish_non_exhaustive()
    }
}

/// What the device gives for a texture that it has no memory for, or `None` if the texture isn't
/// refused.
pub(crate) fn refused_texture(
    device: &Device,
    label: &str,
    width: u32,
    height: u32,
) -> Option<Texture> {
    let refused = REFUSAL.with_borrow_mut(|refusal| {
        refusal
            .as_mut()
            .is_some_and(|refusal| (refusal.refuse)(label, width, height))
    });
    if !refused {
        return None;
    }
    // 256 GiB with wgpu's default limits.
    let limits = device.limits();
    Some(device.create_texture(&TextureDescriptor {
        label: Some(label),
        size: Extent3d {
            width: limits.max_texture_dimension_2d,
            height: limits.max_texture_dimension_2d,
            depth_or_array_layers: limits.max_texture_array_layers,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba32Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
        texture_binding_view_dimension: None,
    }))
}

/// Whether the device's answer comes after the render that asked.
pub(crate) fn answers_late() -> bool {
    REFUSAL.with_borrow(|refusal| refusal.as_ref().is_some_and(|refusal| refusal.answer_late))
}
