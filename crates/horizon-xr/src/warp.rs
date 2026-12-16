//! Application SpaceWarp (`XR_FB_space_warp`): the game draws every other display frame
//! and the headset makes up the ones between from each eye's motion vectors and depth.
//!
//! This module owns the runtime's side: the motion vector and depth swapchains (at the
//! size the runtime recommends), handing their images to the renderer for each eye
//! (`acquire`, `release`), and the info chained to each eye's projection view (`info`).
//! The renderer fills them (gfx/space_warp.rs): the vectors are each point's motion on the
//! picture since the last drawn frame, the head's motion included; the player's walking and
//! turning are told apart from it by `delta` (`appSpaceDeltaPose`).
use crate::blit::EyeChain;
use ash::vk;
use glam::{Quat, Vec3};
use openxr as xr;

/// Colour format of the motion vectors: signed 16-bit floats, as the runtime asks.
pub const MOTION_FORMAT: (vk::Format, wgpu::TextureFormat) =
    (vk::Format::R16G16B16A16_SFLOAT, wgpu::TextureFormat::Rgba16Float);

/// The motion vector and depth images of both eyes.
pub struct SpaceWarp {
    pub size: [u32; 2],
    pub depth_format: wgpu::TextureFormat,
    motion: [EyeChain; 2],
    depth: [EyeChain; 2],
    /// Each eye's images were filled this frame.
    pub filled: [bool; 2],
    /// Each eye's images are acquired (between `acquire` and `release`).
    acquired: [bool; 2],
    /// Distances (metres) at depth 0 and at depth 1: reversed Z, so the far plane first.
    pub range: (f32, f32),
    /// The runtime should not make up frames from this one (a teleport, a menu).
    pub skip: bool,
    /// LOCAL space's move through the game's world since the last drawn frame
    /// (`app_space_delta`): the player's walking and turning, not the head's.
    pub delta: (Quat, Vec3),
}

/// `Inv(LOCAL's pose in the world then) * LOCAL's pose in the world now`, as Meta's sample
/// makes `appSpaceDeltaPose`. A LOCAL point `p` is at `camera + body * (p - at)` in the
/// world; `then` and `now` are `(body, at)`, `moved` the camera's move between them.
pub fn app_space_delta(then: (Quat, Vec3), now: (Quat, Vec3), moved: Vec3) -> (Quat, Vec3) {
    let back = then.0.inverse();
    let turn = (back * now.0).normalize();
    (turn, back * moved - turn * now.1 + then.1)
}

impl SpaceWarp {
    pub fn new(
        session: &xr::Session<xr::Vulkan>,
        device: &wgpu::Device,
        size: [u32; 2],
    ) -> Result<Self, String> {
        let offered = session
            .enumerate_swapchain_formats()
            .map_err(|e| format!("swapchain formats: {e}"))?;
        // Meta recommends D24S8; any depth the runtime takes will do.
        let depth_format = [
            (vk::Format::D24_UNORM_S8_UINT, wgpu::TextureFormat::Depth24PlusStencil8),
            (vk::Format::D32_SFLOAT, wgpu::TextureFormat::Depth32Float),
            (vk::Format::D16_UNORM, wgpu::TextureFormat::Depth16Unorm),
        ]
        .into_iter()
        .find(|(vk_format, _)| offered.contains(&(vk_format.as_raw() as u32)))
        .ok_or("no depth swapchain format")?;
        if !offered.contains(&(MOTION_FORMAT.0.as_raw() as u32)) {
            return Err("no RGBA16F swapchain format".into());
        }
        let motion = [
            EyeChain::with_usage(session, device, MOTION_FORMAT, size, false)?,
            EyeChain::with_usage(session, device, MOTION_FORMAT, size, false)?,
        ];
        let depth = [
            EyeChain::with_usage(session, device, depth_format, size, true)?,
            EyeChain::with_usage(session, device, depth_format, size, true)?,
        ];
        log::info!(
            "Horizon VR: space warp on, motion vectors and depth {}x{}, depth {:?}",
            size[0],
            size[1],
            depth_format.1
        );
        Ok(Self {
            size,
            depth_format: depth_format.1,
            motion,
            depth,
            filled: [false; 2],
            acquired: [false; 2],
            range: (1000.0, 0.05),
            skip: false,
            delta: (Quat::IDENTITY, Vec3::ZERO),
        })
    }

    /// Eye `eye`'s motion vector and depth images to draw into, until `release`.
    pub fn acquire(&mut self, eye: usize) -> Result<(wgpu::TextureView, wgpu::TextureView), String> {
        if self.acquired[eye] {
            return Err("already acquired".into());
        }
        let motion = self.motion[eye].acquire()?.clone();
        let depth = match self.depth[eye].acquire() {
            Ok(view) => view.clone(),
            Err(e) => {
                let _ = self.motion[eye].release();
                return Err(e);
            }
        };
        self.acquired[eye] = true;
        Ok((motion, depth))
    }

    /// Gives eye `eye`'s images back; `filled`: the renderer drew both.
    pub fn release(&mut self, eye: usize, filled: bool) -> Result<(), String> {
        if !self.acquired[eye] {
            return Ok(());
        }
        self.acquired[eye] = false;
        let motion = self.motion[eye].release();
        self.depth[eye].release()?;
        motion?;
        self.filled[eye] = filled;
        Ok(())
    }

    /// The info to chain to eye `eye`'s projection view.
    pub fn info(&self, eye: usize) -> xr::sys::CompositionLayerSpaceWarpInfoFB {
        let rect = xr::Rect2Di {
            offset: xr::Offset2Di { x: 0, y: 0 },
            extent: xr::Extent2Di { width: self.size[0] as i32, height: self.size[1] as i32 },
        };
        let sub = |chain: &EyeChain| xr::sys::SwapchainSubImage {
            swapchain: chain.handle.as_raw(),
            image_rect: rect,
            image_array_index: 0,
        };
        xr::sys::CompositionLayerSpaceWarpInfoFB {
            ty: xr::sys::CompositionLayerSpaceWarpInfoFB::TYPE,
            next: std::ptr::null(),
            layer_flags: if self.skip {
                xr::sys::CompositionLayerSpaceWarpInfoFlagsFB::FRAME_SKIP
            } else {
                xr::sys::CompositionLayerSpaceWarpInfoFlagsFB::EMPTY
            },
            motion_vector_sub_image: sub(&self.motion[eye]),
            app_space_delta_pose: crate::pose(self.delta.0, self.delta.1),
            depth_sub_image: sub(&self.depth[eye]),
            min_depth: 0.0,
            max_depth: 1.0,
            near_z: self.range.0,
            far_z: self.range.1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A LOCAL point now, taken back by the delta, is at the same world place seen from the
    /// last frame's LOCAL space.
    #[test]
    fn the_delta_joins_both_frames_local_spaces() {
        let then = (Quat::from_rotation_y(0.3), Vec3::new(0.1, 1.6, -0.2));
        let now = (Quat::from_rotation_y(0.5), Vec3::new(0.2, 1.5, 0.1));
        let moved = Vec3::new(0.4, 0.0, -0.7);
        let (turn, offset) = app_space_delta(then, now, moved);
        let p = Vec3::new(1.0, 2.0, -3.0);
        let world_now = moved + now.0 * (p - now.1);
        let world_then = then.0 * (turn * p + offset - then.1);
        assert!((world_now - world_then).length() < 1e-4, "{world_now} {world_then}");
        // Nothing moved: no delta, whatever the head does.
        let (turn, offset) = app_space_delta(then, then, Vec3::ZERO);
        assert!(turn.angle_between(Quat::IDENTITY) < 1e-3 && offset.length() < 1e-5);
    }
}
