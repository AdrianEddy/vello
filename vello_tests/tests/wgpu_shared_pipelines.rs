// Copyright 2026 the Vello Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Tests for renderers that share their pipelines (`RenderPipelines`).

use vello_common::color::palette::css::{BLUE, RED};
use vello_common::draw::FillDraw;
use vello_common::kurbo::{Circle, Rect, Shape};
use vello_gpu::{
    RenderOptions, RenderPipelines, RenderSettings, RenderTarget, RenderTargetConfig, Renderer,
    Scene, TextureBindings,
};

use crate::renderer::{lock_wgpu_tests, shared_wgpu_device_queue};

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

fn config(width: u16, height: u16) -> RenderTargetConfig {
    RenderTargetConfig {
        format: FORMAT,
        width,
        height,
    }
}

fn scene(width: u16, height: u16) -> Scene {
    let mut scene = Scene::new(width, height);
    scene.fill(FillDraw::new(
        Rect::new(0.0, 0.0, f64::from(width), f64::from(height)),
        BLUE,
    ));
    let circle = Circle::new((f64::from(width) / 2.0, f64::from(height) / 2.0), 9.5).to_path(0.1);
    scene.fill(FillDraw::new(&circle, RED));
    scene
}

/// Render `scene` with `renderer` into a new texture and read it back.
fn render_and_read_back(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    renderer: &mut Renderer,
    resources: &mut vello_gpu::Resources,
    scene: &Scene,
) -> Vec<u8> {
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
    renderer
        .render(
            scene,
            resources,
            &mut encoder,
            RenderTarget {
                view: &view,
                depth_view: None,
            },
            &TextureBindings::new(),
            RenderOptions::default(),
        )
        .unwrap();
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
    queue.submit([encoder.finish()]);
    buffer
        .slice(..)
        .map_async(wgpu::MapMode::Read, |result| result.unwrap());
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    let mapped = buffer.slice(..).get_mapped_range().unwrap();
    mapped
        .chunks_exact(bytes_per_row as usize)
        .flat_map(|row| &row[..width as usize * 4])
        .copied()
        .collect()
}

#[test]
fn renderers_sharing_pipelines_render_as_one_with_its_own() {
    let _gpu_guard = lock_wgpu_tests();
    let (device, queue) = shared_wgpu_device_queue();

    let (mut first, mut first_resources) = Renderer::new(&device, &queue, &config(32, 24));
    let pipelines = first.pipelines().clone();
    assert_eq!(pipelines.format(), FORMAT);

    // A second renderer, for a target of another size, takes the first one's pipelines.
    let (mut second, mut second_resources) = Renderer::new_with_pipelines(
        &device,
        &queue,
        &config(48, 40),
        RenderSettings::default(),
        pipelines.clone(),
    );
    assert!(second.pipelines().is_same(first.pipelines()));

    // A set made apart is another set, and renders the same.
    let separate = RenderPipelines::new(&device, FORMAT, None);
    assert!(!separate.is_same(&pipelines));
    let (mut third, mut third_resources) = Renderer::new_with_pipelines(
        &device,
        &queue,
        &config(48, 40),
        RenderSettings::default(),
        separate,
    );

    let small = scene(32, 24);
    let large = scene(48, 40);
    let first_small =
        render_and_read_back(&device, &queue, &mut first, &mut first_resources, &small);
    let second_large =
        render_and_read_back(&device, &queue, &mut second, &mut second_resources, &large);
    let third_large =
        render_and_read_back(&device, &queue, &mut third, &mut third_resources, &large);
    assert_eq!(second_large, third_large);

    // The first renderer still renders as before after the second rendered with its pipelines.
    let first_again =
        render_and_read_back(&device, &queue, &mut first, &mut first_resources, &small);
    assert_eq!(first_small, first_again);
    // The scene's corner is the blue background, its centre the red circle.
    assert_eq!(&second_large[..4], &[0, 0, 255, 255]);
    let centre = ((20 * 48 + 24) * 4) as usize;
    assert_eq!(&second_large[centre..centre + 4], &[255, 0, 0, 255]);
}

#[test]
#[should_panic(expected = "another render target format")]
fn pipelines_for_another_format_are_refused() {
    let _gpu_guard = lock_wgpu_tests();
    let (device, queue) = shared_wgpu_device_queue();
    let pipelines = RenderPipelines::new(&device, wgpu::TextureFormat::Bgra8Unorm, None);
    let _ = Renderer::new_with_pipelines(
        &device,
        &queue,
        &config(8, 8),
        RenderSettings::default(),
        pipelines,
    );
}

#[test]
#[should_panic(expected = "another device")]
fn pipelines_of_another_device_are_refused() {
    let _gpu_guard = lock_wgpu_tests();
    let (device, _) = shared_wgpu_device_queue();
    let pipelines = RenderPipelines::new(&device, FORMAT, None);

    let instance = wgpu::Instance::default();
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .expect("Failed to find an appropriate adapter");
    let (other, other_queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
            .expect("Failed to create device");
    let _ = Renderer::new_with_pipelines(
        &other,
        &other_queue,
        &config(8, 8),
        RenderSettings::default(),
        pipelines,
    );
}
