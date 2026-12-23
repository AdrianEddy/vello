// Copyright 2026 the Vello Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Tests for renders whose intermediate textures the device has no memory for.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use vello_common::color::palette::css::{BLACK, BLUE, GREEN, RED, WHITE, YELLOW};
use vello_common::color::{AlphaColor, Srgb};
use vello_common::draw::{FillDraw, Layer};
use vello_common::filter_effects::{EdgeMode, Filter, FilterPrimitive};
use vello_common::kurbo::{Affine, Rect};
use vello_common::peniko::Gradient;
use vello_gpu::test_hooks::TextureRefusal;
use vello_gpu::{
    IntermediateTextureError, RenderError, RenderOptions, RenderTarget, RenderTargetConfig,
    Renderer, Resources, Scene, TextureBindings,
};

use crate::renderer::lock_wgpu_tests;

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
/// Its layers fit into intermediate textures of the default minimum size.
const SMALL: (u16, u16) = (100, 40);
/// Its layers need larger intermediate textures.
const LARGE: (u16, u16) = (600, 40);
/// The intermediate textures of its layers are large enough for those of `LARGE`, which a drop
/// shadow makes wider than the scene.
const LARGER: (u16, u16) = (700, 40);

/// A device of its own, since the tests look at every error that reaches its handler.
struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    errors: Arc<Mutex<Vec<String>>>,
    _guard: MutexGuard<'static, ()>,
}

impl Gpu {
    fn new() -> Self {
        let guard = lock_wgpu_tests();
        let mut instance = wgpu::InstanceDescriptor::new_without_display_handle_from_env();
        // `TextureRefusal` relies on it.
        instance.memory_budget_thresholds.for_resource_creation = Some(95);
        let adapter = pollster::block_on(
            wgpu::Instance::new(instance).request_adapter(&wgpu::RequestAdapterOptions::default()),
        )
        .expect("Failed to find an appropriate adapter");
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
                .expect("Failed to create device");
        let errors = Arc::new(Mutex::new(Vec::new()));
        let reported = Arc::clone(&errors);
        device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
            reported
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(error.to_string());
        }));
        Self {
            device,
            queue,
            errors,
            _guard: guard,
        }
    }

    /// A device for tests that refuse textures, or `None` where that could ask the driver for a
    /// huge texture.
    fn that_refuses() -> Option<Self> {
        let gpu = Self::new();
        let adapter = gpu.device.adapter_info();
        if TextureRefusal::is_safe_on(&adapter) {
            return Some(gpu);
        }
        println!("Skipped: textures can't be refused safely on {adapter:?}");
        None
    }

    /// The errors that no error scope caught since the last call.
    fn take_errors(&self) -> Vec<String> {
        std::mem::take(&mut *self.errors.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn canvas(&self) -> Canvas<'_> {
        let config = RenderTargetConfig {
            format: FORMAT,
            width: 16,
            height: 16,
        };
        let (renderer, resources) = Renderer::new(&self.device, &self.queue, &config);
        Canvas {
            gpu: self,
            renderer,
            resources,
        }
    }

    /// What a renderer that was never refused anything makes of `scene`.
    fn expected(&self, scene: &Scene) -> Vec<u8> {
        let pixels = self.canvas().render(scene).unwrap();
        assert_eq!(self.take_errors(), [""; 0], "nothing was refused");
        pixels
    }
}

struct Canvas<'a> {
    gpu: &'a Gpu,
    renderer: Renderer,
    resources: Resources,
}

impl Canvas<'_> {
    /// Render `scene` into a new texture of its size and read it back.
    fn render(&mut self, scene: &Scene) -> Result<Vec<u8>, RenderError> {
        let Gpu { device, queue, .. } = self.gpu;
        let (width, height) = (u32::from(scene.width()), u32::from(scene.height()));
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let mut options = RenderOptions::default();
        options.offset = (3, 5);
        let result = self.renderer.render(
            scene,
            &mut self.resources,
            &mut encoder,
            RenderTarget {
                view: &view,
                depth_view: None,
            },
            &TextureBindings::new(),
            options,
        );
        let bytes_per_row = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(bytes_per_row * height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bytes_per_row),
                    rows_per_image: None,
                },
            },
            size,
        );
        // Also after an error, which must leave the encoder usable.
        queue.submit([encoder.finish()]);
        result?;
        buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, |result| result.unwrap());
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let mapped = buffer.slice(..).get_mapped_range().unwrap();
        Ok(mapped
            .chunks_exact(bytes_per_row as usize)
            .flat_map(|row| &row[..width as usize * 4])
            .copied()
            .collect())
    }
}

/// A gradient of `colors` with `layers` nested layers on it, at most two.
///
/// The first needs an intermediate texture, and the second, which has a drop shadow, two more.
fn scene((width, height): (u16, u16), layers: usize, colors: [AlphaColor<Srgb>; 2]) -> Scene {
    let bounds = Rect::new(0.0, 0.0, f64::from(width), f64::from(height));
    let mut scene = Scene::new(width, height);
    let gradient = Gradient::new_linear((0.0, 0.0), (bounds.x1, 0.0)).with_stops(colors);
    scene.fill(FillDraw::new(bounds, &gradient));
    let opacity = Layer::default().with_opacity(0.5);
    let shadow =
        Layer::default().with_filter(Filter::from_primitive(FilterPrimitive::DropShadow {
            dx: 4.0,
            dy: 4.0,
            std_deviation: 2.0,
            color: BLACK,
            edge_mode: EdgeMode::None,
        }));
    for (index, layer) in [opacity, shadow].into_iter().take(layers).enumerate() {
        scene.push_layer(layer, Affine::IDENTITY);
        let inset = -8.0 * (index + 1) as f64;
        scene.fill(FillDraw::new(bounds.inset(inset), [GREEN, YELLOW][index]));
    }
    for _ in 0..layers {
        scene.pop_layer();
    }
    scene
}

fn is_intermediate(label: &str) -> bool {
    matches!(label, "Layer Intermediate Texture" | "Scratch Texture")
}

/// Refuses the intermediate textures for which `refuse` returns `true`, given how many were made
/// before them and their width. Also returns their count.
fn refuse_intermediate(
    late: bool,
    refuse: impl Fn(usize, u32) -> bool + 'static,
) -> (TextureRefusal, Rc<Cell<usize>>) {
    let made = Rc::new(Cell::new(0));
    let count = Rc::clone(&made);
    let refuse = move |label: &str, width, _| {
        is_intermediate(label) && refuse(made.replace(made.get() + 1), width)
    };
    let refusal = if late {
        TextureRefusal::answered_late(refuse)
    } else {
        TextureRefusal::new(refuse)
    };
    (refusal, count)
}

fn is_out_of_memory(result: &Result<Vec<u8>, RenderError>) -> bool {
    matches!(
        result,
        Err(RenderError::IntermediateTexture(
            IntermediateTextureError::OutOfMemory
        ))
    )
}

#[test]
fn a_refused_texture_fails_only_the_render_that_needs_it() {
    let Some(gpu) = Gpu::that_refuses() else {
        return;
    };
    let small = scene(SMALL, 2, [WHITE, BLUE]);
    let large = scene(LARGE, 2, [RED, BLUE]);
    let small_expected = gpu.expected(&small);
    let large_expected = gpu.expected(&large);

    let mut wrong = Vec::new();
    // What the renderer has rendered before, and the textures that the large scene then lacks.
    let cases = [
        ("nothing", None, 3),
        ("too small textures", Some(&small), 3),
        ("one large texture", Some(&scene(LARGER, 1, [RED, BLUE])), 2),
    ];
    for (name, before, lacks) in cases {
        for refused in 0..lacks {
            let mut canvas = gpu.canvas();
            if let Some(before) = before {
                canvas.render(before).unwrap();
            }

            let (refusal, made) = refuse_intermediate(false, move |index, _| index == refused);
            let result = canvas.render(&large);
            assert_eq!(made.get(), lacks, "after {name}");
            drop(refusal);

            let outcome = (
                is_out_of_memory(&result),
                canvas.render(&small).unwrap() == small_expected,
                canvas.render(&large).unwrap() == large_expected,
                gpu.take_errors(),
            );
            if outcome != (true, true, true, Vec::new()) {
                wrong.push(format!(
                    "after {name}, texture {refused} refused: \
                     (out of memory, small right, large right, errors) = {outcome:?}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_renderer_keeps_its_textures_while_larger_ones_are_refused() {
    let Some(gpu) = Gpu::that_refuses() else {
        return;
    };
    let small = scene(SMALL, 2, [WHITE, BLUE]);
    let large = scene(LARGE, 2, [RED, BLUE]);
    let small_expected = gpu.expected(&small);
    let large_expected = gpu.expected(&large);
    let mut canvas = gpu.canvas();
    canvas.render(&small).unwrap();

    let (refusal, made) = refuse_intermediate(false, |_, width| width > 512);
    for _ in 0..3 {
        assert!(is_out_of_memory(&canvas.render(&large)));
        let made_for_large = made.take();
        assert!(canvas.render(&small).unwrap() == small_expected);
        assert_eq!((made_for_large, made.take()), (3, 0));
    }
    drop(refusal);

    assert!(canvas.render(&large).unwrap() == large_expected);
    assert_eq!(gpu.take_errors(), [""; 0]);
}

#[test]
fn only_the_textures_that_a_render_needs_grow() {
    let gpu = Gpu::new();
    let scenes = [(SMALL, 2), (LARGER, 1), (LARGE, 2), (SMALL, 2)]
        .map(|(size, layers)| scene(size, layers, [RED, BLUE]));
    let expected = scenes.each_ref().map(|scene| gpu.expected(scene));

    let mut canvas = gpu.canvas();
    let (_count_only, made) = refuse_intermediate(false, |_, _| false);
    let made = scenes.each_ref().map(|scene| {
        let pixels = canvas.render(scene).unwrap();
        (made.take(), pixels)
    });

    assert_eq!(made.each_ref().map(|(count, _)| *count), [3, 1, 2, 0]);
    assert!(made.map(|(_, pixels)| pixels) == expected);
}

/// On the browser's WebGPU backend, the commands that used a refused texture are lost before the
/// renderer hears of it, along with what was uploaded with them.
#[test]
fn renders_are_right_again_after_a_late_refusal() {
    let Some(gpu) = Gpu::that_refuses() else {
        return;
    };
    // Without layers, it draws with the target size and the gradient of the lost render.
    let plain = scene(LARGE, 0, [RED, BLUE]);
    let small = scene(SMALL, 2, [WHITE, BLUE]);
    let large = scene(LARGE, 2, [RED, BLUE]);
    let expected = [&plain, &small, &large].map(|scene| gpu.expected(scene));

    let mut wrong = Vec::new();
    for refused in 0..3 {
        let mut canvas = gpu.canvas();
        canvas.render(&small).unwrap();

        let (refusal, _) = refuse_intermediate(true, move |index, _| index == refused);
        let lost = canvas.render(&large);
        drop(refusal);
        assert!(lost.is_ok_and(|pixels| pixels != expected[2]));
        assert_ne!(gpu.take_errors(), [""; 0]);

        let right = [&plain, &small, &large].map(|scene| canvas.render(scene).unwrap()) == expected;
        let errors = gpu.take_errors();
        if !right || !errors.is_empty() {
            wrong.push(format!(
                "texture {refused} refused: right = {right}, errors = {errors:?}"
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
