// Copyright 2026 the Vello Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Uploads through a belt whose chunks are not mapped any more, on wgpu's noop device, which copies
//! between buffers and draws nothing.

extern crate std;

use super::UploadStagingBelt;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::num::NonZeroU64;
use std::sync::{Mutex, PoisonError};
use wgpu::{
    Buffer, BufferUsages, CommandEncoder, CommandEncoderDescriptor, Device, Queue, Texture,
    TextureUsages,
};

/// The largest buffer of the tests' devices.
const LARGEST: u64 = 1 << 20;
/// More than half of it, so that a belt that has seen it makes chunks of the largest size, and
/// `prepare` has no reason to replace it later.
const WARM_UP: u64 = 600 << 10;
/// A row of the tests' textures.
const ROW: u64 = 256;

#[derive(Clone, Copy, Debug)]
enum Upload {
    Buffer,
    Texture,
}

struct Gpu {
    device: Device,
    queue: Queue,
    belt: UploadStagingBelt,
    /// The errors that reached the device's handler.
    errors: Arc<Mutex<Vec<String>>>,
}

impl Gpu {
    /// A device, and a belt that has one free chunk, of the largest size.
    fn new() -> Self {
        let (device, queue) = Device::noop(&wgpu::DeviceDescriptor {
            required_limits: wgpu::Limits {
                max_buffer_size: LARGEST,
                max_storage_buffer_binding_size: LARGEST,
                ..Default::default()
            },
            ..Default::default()
        });
        let errors = Arc::new(Mutex::new(Vec::new()));
        let reported = Arc::clone(&errors);
        device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
            reported
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(error.to_string());
        }));
        let belt = UploadStagingBelt::new(&device, &queue);
        let mut gpu = Self {
            device,
            queue,
            belt,
            errors,
        };
        gpu.free_chunks([WARM_UP]);
        let [made] = gpu.free_chunks([WARM_UP]);
        let [reused] = gpu.free_chunks([WARM_UP]);
        assert_eq!(made, reused, "premise: the belt has a free chunk");
        assert_eq!(made.size(), LARGEST, "premise");
        gpu
    }

    fn errors(&self) -> String {
        let mut errors = self.errors.lock().unwrap_or_else(PoisonError::into_inner);
        core::mem::take(&mut *errors).join("\n")
    }

    fn encoder(&self) -> CommandEncoder {
        self.device
            .create_command_encoder(&CommandEncoderDescriptor::default())
    }

    fn buffer(&self) -> Buffer {
        self.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: ROW,
            usage: BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        })
    }

    fn texture(&self, rows: u64) -> Texture {
        self.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width: 64,
                height: u32::try_from(rows).unwrap(),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        })
    }

    /// Uploads a row of `byte` into `target`.
    fn write(&mut self, encoder: &mut CommandEncoder, target: &Buffer, byte: u8) {
        let size = NonZeroU64::new(ROW).unwrap();
        self.belt
            .write_buffer(encoder, target, 0, size, [&[byte; ROW as usize][..]]);
    }

    /// Submits the render recorded in `encoder` and waits until its work is done, so that the belt
    /// has its chunks back. Returns whether wgpu took it.
    fn submit(&mut self, encoder: CommandEncoder) -> bool {
        self.belt.finish_and_recall_on_submit(&encoder);
        let taken = self.queue.submit([encoder.finish()]).is_some();
        // An error if the device is lost.
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        taken
    }

    /// The chunks of a render that uses `sizes` bytes of the belt, which are free afterwards.
    fn free_chunks<const N: usize>(&mut self, sizes: [u64; N]) -> [Buffer; N] {
        self.belt.prepare(&self.device, 0);
        let chunks = sizes.map(|size| {
            let size = NonZeroU64::new(size).unwrap();
            // As an upload of this size counts for the belt's next chunks.
            self.belt.frame_allocated += size.get();
            self.belt.write_belt(size, 4, []).0
        });
        let encoder = self.encoder();
        assert!(self.submit(encoder), "premise");
        chunks
    }

    /// Records a render of one upload.
    fn record(&mut self, upload: Upload) -> CommandEncoder {
        let mut encoder = self.encoder();
        self.belt.prepare(&self.device, ROW);
        match upload {
            Upload::Buffer => {
                let target = self.buffer();
                self.write(&mut encoder, &target, 1);
            }
            Upload::Texture => {
                let texture = self.texture(1);
                self.belt
                    .upload_texture(&mut encoder, &texture, &[1; ROW as usize], 4);
            }
        }
        encoder
    }

    /// The bytes of `buffer`.
    fn read(&self, buffer: &Buffer) -> Vec<u8> {
        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: buffer.size(),
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self.encoder();
        encoder.copy_buffer_to_buffer(buffer, 0, &readback, 0, buffer.size());
        self.queue.submit([encoder.finish()]);
        readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, |result| result.unwrap());
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        readback.slice(..).get_mapped_range().unwrap().to_vec()
    }
}

/// The chunk of a render that a lost device refuses can't be mapped again.
#[test]
fn a_render_after_a_refused_one_on_a_lost_device_comes_to_its_end() {
    for upload in [Upload::Buffer, Upload::Texture] {
        let mut gpu = Gpu::new();
        let encoder = gpu.record(upload);
        gpu.device.destroy();
        assert!(!gpu.submit(encoder), "{upload:?}: the device is lost");
        for _ in 0..2 {
            let encoder = gpu.record(upload);
            assert!(!gpu.submit(encoder), "{upload:?}");
        }
    }
}

/// `Device::destroy` unmaps the free chunk, and the next poll destroys it.
#[test]
fn a_render_after_a_loss_between_two_comes_to_its_end() {
    for upload in [Upload::Buffer, Upload::Texture] {
        for polled in [false, true] {
            let mut gpu = Gpu::new();
            gpu.device.destroy();
            if polled {
                let _ = gpu.device.poll(wgpu::PollType::wait_indefinitely());
            }
            let encoder = gpu.record(upload);
            assert!(!gpu.submit(encoder), "{upload:?}, polled: {polled}");
        }
    }
}

/// An upload over the largest buffer has a chunk that can't be created. wgpu refuses its render as a
/// whole, and the later ones are right.
#[test]
fn an_upload_without_a_chunk_costs_its_own_render() {
    let mut gpu = Gpu::new();
    let rows = LARGEST / ROW + 1;
    let (first, texture) = (gpu.buffer(), gpu.texture(rows));
    let mut encoder = gpu.encoder();
    gpu.belt.prepare(&gpu.device, (1 + rows) * ROW);
    gpu.write(&mut encoder, &first, 2);
    gpu.belt
        .upload_texture(&mut encoder, &texture, &vec![2; (rows * ROW) as usize], 4);
    assert!(!gpu.submit(encoder));
    assert_ne!(gpu.errors(), "", "wgpu says why");
    assert_eq!(gpu.read(&first), [0; ROW as usize]);

    for byte in 3..6 {
        let target = gpu.buffer();
        let mut encoder = gpu.encoder();
        gpu.belt.prepare(&gpu.device, ROW);
        gpu.write(&mut encoder, &target, byte);
        assert!(gpu.submit(encoder));
        assert_eq!(gpu.read(&target), [byte; ROW as usize]);
    }
    assert_eq!(gpu.errors(), "");
}

/// A render that has written into one chunk when it is handed another that is not mapped keeps what
/// it wrote.
#[test]
fn a_render_keeps_its_uploads_when_a_later_chunk_is_not_mapped() {
    let mut gpu = Gpu::new();
    // The second doesn't fit beside the first.
    let free = gpu.free_chunks([ROW, LARGEST]);
    assert_ne!(free[0], free[1], "premise");

    let mut encoder = gpu.encoder();
    gpu.belt.prepare(&gpu.device, 0);
    let (first, second) = (gpu.buffer(), gpu.buffer());
    let row = NonZeroU64::new(ROW).unwrap();
    let (chunk, offset, _) = gpu.belt.write_belt(row, 4, [&[3; ROW as usize][..]]);
    encoder.copy_buffer_to_buffer(&chunk, offset, &first, 0, ROW);
    assert!(free.contains(&chunk), "premise: a free chunk is used again");
    for other in free.iter().filter(|&other| *other != chunk) {
        other.unmap();
    }
    let largest = NonZeroU64::new(LARGEST).unwrap();
    let bytes = vec![4; LARGEST as usize];
    let (chunk, offset, _) = gpu.belt.write_belt(largest, 4, [&bytes[..]]);
    encoder.copy_buffer_to_buffer(&chunk, offset, &second, 0, ROW);
    assert!(!free.contains(&chunk), "a new chunk");
    assert!(gpu.submit(encoder));
    assert_eq!(gpu.errors(), "");
    assert_eq!(gpu.read(&first), [3; ROW as usize]);
    assert_eq!(gpu.read(&second), [4; ROW as usize]);
}
