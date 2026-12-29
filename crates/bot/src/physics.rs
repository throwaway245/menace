//! Player movement.
//!
//! This is a compact re-implementation of the parts of vanilla's
//! `LivingEntity#travel` / `Player#aiStep` that matter for a client-side
//! player: gravity, drag, walking acceleration, jumping, swimming and swept
//! AABB collision against the loaded world.
//!
//! The server stays authoritative — it sends `Synchronize Player Position`
//! whenever it disagrees — so this only has to be *plausible*, not perfect.

use menace_world::World;

use crate::state::{Input, PlayerState, Vec3};

pub const GRAVITY: f64 = 0.08;
pub const DRAG: f64 = 0.98;
pub const JUMP_VELOCITY: f64 = 0.42;
pub const WALK_SPEED: f64 = 0.1;
pub const SPRINT_SPEED: f64 = 0.13;
pub const SNEAK_SPEED: f64 = 0.03;
pub const FLY_SPEED: f64 = 0.22;
pub const SWIM_DRAG: f64 = 0.8;

pub const PLAYER_WIDTH: f64 = 0.6;
pub const PLAYER_HEIGHT: f64 = 1.8;

/// Advance the player by one 1/20 s tick.
///
/// Returns `true` if the resulting position/rotation differs from the input,
/// i.e. whether a movement packet is worth sending.
pub fn tick(world: &World, state: &mut PlayerState, input: &Input) -> bool {
    let before = (state.position, state.yaw, state.pitch, state.on_ground);

    // Hold still until the chunk under the player has arrived. Otherwise a
    // teleport into unloaded terrain lets gravity pull the player through the
    // void (the client then reports a position far below the world).
    if !state.flying
        && !world.has_chunk_at(state.position.x.floor() as i32, state.position.z.floor() as i32)
    {
        state.velocity = Vec3::default();
        return false;
    }

    if let Some(yaw) = input.yaw {
        state.yaw = yaw.rem_euclid(360.0);
    }
    if let Some(pitch) = input.pitch {
        state.pitch = pitch.clamp(-90.0, 90.0);
    }
    state.sneaking = input.sneak;
    state.sprinting = input.sprint && !input.sneak;

    let in_water = world.is_water(
        state.position.x.floor() as i32,
        (state.position.y + 0.4).floor() as i32,
        state.position.z.floor() as i32,
    );

    // --- desired horizontal velocity from input, in the yaw frame
    let mut forward = input.forward.clamp(-1.0, 1.0) as f64;
    let mut strafe = input.strafe.clamp(-1.0, 1.0) as f64;
    let mag = (forward * forward + strafe * strafe).sqrt();
    if mag > 1.0 {
        forward /= mag;
        strafe /= mag;
    }

    let speed = if state.flying {
        FLY_SPEED
    } else if input.sneak {
        SNEAK_SPEED
    } else if input.sprint {
        SPRINT_SPEED
    } else {
        WALK_SPEED
    };
    let speed = speed * if in_water { 0.5 } else { 1.0 };

    let yaw_rad = (state.yaw as f64).to_radians();
    let (sin, cos) = (yaw_rad.sin(), yaw_rad.cos());
    // vanilla: x += strafe*cos - forward*sin ; z += forward*cos + strafe*sin
    let want_x = (strafe * cos - forward * sin) * speed;
    let want_z = (forward * cos + strafe * sin) * speed;

    if state.flying {
        state.velocity.x = want_x;
        state.velocity.z = want_z;
        state.velocity.y = if input.jump {
            0.4
        } else if input.sneak {
            -0.4
        } else {
            0.0
        };
        // vertical look control while flying
        if input.jump && input.forward.abs() > 0.0 {
            state.velocity.y += forward * state.pitch as f64 / 90.0 * 0.4;
        }
    } else {
        // accelerate towards the wanted velocity (slipperier in the air)
        let control = if state.on_ground { 0.6 } else { 0.12 };
        state.velocity.x += (want_x - state.velocity.x) * control;
        state.velocity.z += (want_z - state.velocity.z) * control;

        if in_water {
            state.velocity.y += if input.jump { 0.04 } else { -0.02 };
            state.velocity.y *= 0.9;
            state.velocity.x *= 0.95;
            state.velocity.z *= 0.95;
        } else {
            if input.jump && state.on_ground {
                state.velocity.y = JUMP_VELOCITY;
                state.on_ground = false;
                if input.sprint {
                    state.velocity.x += -sin * 0.2;
                    state.velocity.z += cos * 0.2;
                }
            }
            state.velocity.y -= GRAVITY;
            state.velocity.y *= DRAG;
        }
    }

    // --- integrate with swept collision, one axis at a time
    state.on_ground = false;
    move_y(world, state, state.velocity.y);
    move_horizontal(world, state, state.velocity.x, state.velocity.z);

    if !state.flying {
        if state.on_ground {
            state.velocity.x *= 0.6;
            state.velocity.z *= 0.6;
        }
    }

    state.tick += 1;

    state.position != before.0
        || (state.yaw, state.pitch) != (before.1, before.2)
        || state.on_ground != before.3
}

fn player_box(pos: Vec3) -> ((f64, f64, f64), (f64, f64, f64)) {
    let half = PLAYER_WIDTH / 2.0;
    (
        (pos.x - half, pos.y, pos.z - half),
        (pos.x + half, pos.y + PLAYER_HEIGHT, pos.z + half),
    )
}

fn collides(world: &World, pos: Vec3) -> bool {
    let (min, max) = player_box(pos);
    world.box_collides(min, max)
}

/// Vertical movement.  Splits the move into sub-steps so we cannot tunnel
/// through a block, and snaps onto the surface we land on.
fn move_y(world: &World, state: &mut PlayerState, amount: f64) {
    if amount == 0.0 {
        // still need to know whether we are standing on something
        state.on_ground = collides_below(world, state.position);
        return;
    }
    let steps = (amount.abs() / 0.2).ceil().max(1.0) as usize;
    let step = amount / steps as f64;
    let mut pos = state.position;
    for _ in 0..steps {
        let mut candidate = pos;
        candidate.y += step;
        if collides(world, candidate) {
            if step < 0.0 {
                // landing: rest on top of the block we bumped into
                let surface = candidate.y.floor() + 1.0;
                let mut landed = pos;
                landed.y = surface;
                if !collides(world, landed) {
                    pos = landed;
                }
                state.on_ground = true;
            }
            state.velocity.y = 0.0;
            break;
        }
        pos = candidate;
    }
    state.position = pos;
    if !state.on_ground {
        state.on_ground = collides_below(world, state.position);
    }
}

fn collides_below(world: &World, pos: Vec3) -> bool {
    let half = PLAYER_WIDTH / 2.0;
    world.box_collides(
        (pos.x - half, pos.y - 0.05, pos.z - half),
        (pos.x + half, pos.y, pos.z + half),
    )
}

/// Horizontal movement, one axis at a time so we slide along walls.
fn move_horizontal(world: &World, state: &mut PlayerState, dx: f64, dz: f64) {
    // Vanilla's `maybeBackOffFromEdge`: while sneaking on the ground, shrink
    // each axis until its footprint would still have ground below — a
    // sneaking player never walks off the block they stand on.  This also
    // stops sneak-step-ups, exactly like holding shift in vanilla.
    let dx = back_off_from_edge(world, state, dx, true);
    let dz = back_off_from_edge(world, state, dz, false);
    let start = state.position;
    let intended = Vec3::new(start.x + dx, start.y, start.z + dz);
    // Vanilla's `maxUpStep`: if the intended footprint is obstructed, try to
    // step onto a slab or a single block first.  Only if neither fits do we
    // fall back to sliding along the wall.
    if !state.flying && state.on_ground && !collides(world, start) && collides(world, intended) {
        if let Some(candidate) = try_step_up(world, state, intended) {
            state.position = candidate;
            return;
        }
    }
    state.position = sweep(world, start, dx, true);
    state.position = sweep(world, state.position, dz, false);
}

/// Vanilla's `maxUpStep` for a walking player: how far below the feet we look
/// for ground when deciding whether a step is safe.
const MAX_UP_STEP: f64 = 0.6;

/// While sneaking on the ground, shrink the attempted axis move in 0.05 steps
/// until the box moved by the remainder still rests on ground within
/// `MAX_UP_STEP` below the feet.  A sneaking player therefore stops at the
/// edge instead of walking off it.
fn back_off_from_edge(world: &World, state: &PlayerState, mut amount: f64, is_x: bool) -> f64 {
    if state.flying || !state.sneaking || !state.on_ground || amount == 0.0 {
        return amount;
    }
    let half = PLAYER_WIDTH / 2.0;
    let has_ground_with = |offset: f64| -> bool {
        let (dx, dz) = if is_x { (offset, 0.0) } else { (0.0, offset) };
        world.box_collides(
            (
                state.position.x + dx - half,
                state.position.y - MAX_UP_STEP,
                state.position.z + dz - half,
            ),
            (
                state.position.x + dx + half,
                state.position.y,
                state.position.z + dz + half,
            ),
        )
    };
    while amount != 0.0 && !has_ground_with(amount) {
        if amount.abs() <= 0.05 {
            amount = 0.0;
        } else if amount > 0.0 {
            amount -= 0.05;
        } else {
            amount += 0.05;
        }
    }
    amount
}

fn sweep(world: &World, start: Vec3, amount: f64, is_x: bool) -> Vec3 {
    if amount == 0.0 {
        return start;
    }
    let steps = (amount.abs() / 0.2).ceil().max(1.0) as usize;
    let step = amount / steps as f64;
    let mut pos = start;
    for _ in 0..steps {
        let mut candidate = pos;
        if is_x {
            candidate.x += step;
        } else {
            candidate.z += step;
        }
        if collides(world, candidate) {
            break;
        }
        pos = candidate;
    }
    pos
}

/// Find the first height (0.5 slab, then 1.0 block) at the intended
/// footprint where the player fits.
fn try_step_up(world: &World, _state: &PlayerState, intended: Vec3) -> Option<Vec3> {
    for height in [0.5, 1.0] {
        let candidate = Vec3::new(intended.x, intended.y + height, intended.z);
        if !collides(world, candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Direction vector for a yaw/pitch pair (unit length).
pub fn look_vector(yaw: f32, pitch: f32) -> (f64, f64, f64) {
    let yaw = (yaw as f64).to_radians();
    let pitch = (pitch as f64).to_radians();
    (
        -yaw.sin() * pitch.cos(),
        -pitch.sin(),
        yaw.cos() * pitch.cos(),
    )
}

/// Yaw (degrees) that points from `from` to `to`.
pub fn yaw_to(from: Vec3, to: Vec3) -> f32 {
    let dx = to.x - from.x;
    let dz = to.z - from.z;
    // the forward vector is (-sin yaw, cos yaw), so x has to be negated here
    ((-dx).atan2(dz).to_degrees() as f32).rem_euclid(360.0)
}

/// Pitch (degrees) that points from `from` to `to`.
pub fn pitch_to(from: Vec3, to: Vec3) -> f32 {
    let dx = to.x - from.x;
    let dy = to.y - from.y;
    let dz = to.z - from.z;
    let horizontal = (dx * dx + dz * dz).sqrt();
    (-(dy.atan2(horizontal)).to_degrees()) as f32
}

#[cfg(test)]
mod tests {
    use super::*;
    use menace_world::{BlockTable, World};

    fn flat_world(floor_y: i32) -> World {
        let mut world = World::new(-64, 384);
        world.ensure_chunk(0, 0);
        let stone = BlockTable::get().state_id("stone").unwrap();
        for x in -8..24 {
            for z in -8..24 {
                world.ensure_chunk(x >> 4, z >> 4);
                for y in (floor_y - 3)..=floor_y {
                    world.set_block(x, y, z, stone);
                }
            }
        }
        world
    }

    #[test]
    fn holds_still_without_loaded_chunk() {
        let world = World::new(-64, 384);
        let mut state = PlayerState::default();
        state.position = Vec3::new(64.5, 150.0, -1.5);
        for _ in 0..40 {
            tick(&world, &mut state, &Input::default());
        }
        assert_eq!(state.position.y, 150.0);
    }

    #[test]
    fn gravity_pulls_the_player_down_onto_the_floor() {
        let world = flat_world(64);
        let mut state = PlayerState::default();
        state.position = Vec3::new(8.0, 70.0, 8.0);
        let input = Input::default();
        for _ in 0..100 {
            tick(&world, &mut state, &input);
        }
        assert!(
            (state.position.y - 65.0).abs() < 0.2,
            "expected to rest at y=65, got {}",
            state.position.y
        );
        assert!(state.on_ground, "should be on the ground");
    }

    #[test]
    fn walking_forward_moves_along_positive_z() {
        let world = flat_world(64);
        let mut state = PlayerState::default();
        state.position = Vec3::new(8.0, 65.0, 8.0);
        state.on_ground = true;
        let input = Input {
            forward: 1.0,
            yaw: Some(0.0), // yaw 0 == facing +Z
            ..Default::default()
        };
        for _ in 0..20 {
            tick(&world, &mut state, &input);
        }
        assert!(state.position.z > 9.0, "z should increase, got {}", state.position.z);
        assert!(
            (state.position.x - 8.0).abs() < 0.5,
            "should not drift sideways, x = {}",
            state.position.x
        );
    }

    #[test]
    fn walks_up_single_blocks() {
        let mut world = flat_world(64);
        let stone = BlockTable::get().state_id("stone").unwrap();
        // a 1-high block a couple of tiles ahead, as a doorstep would be
        world.set_block(8, 65, 12, stone);
        let mut state = PlayerState::default();
        state.position = Vec3::new(8.0, 65.0, 8.0);
        state.on_ground = true;
        let input = Input {
            forward: 1.0,
            yaw: Some(0.0),
            ..Default::default()
        };
        let mut max_y = 0.0f64;
        for _ in 0..80 {
            tick(&world, &mut state, &input);
            max_y = max_y.max(state.position.y);
        }
        // The player walks over the doorstep (z passes 12) and climbs it (y
        // rises above the floor level) — the wall is not a wall here.
        assert!(
            state.position.z > 12.6,
            "did not walk onto/past the block: z = {}",
            state.position.z
        );
        assert!(
            max_y > 65.6,
            "did not step up onto the block: max y = {}",
            max_y
        );
    }

    #[test]
    fn walking_into_a_wall_stops() {
        let mut world = flat_world(64);
        let stone = BlockTable::get().state_id("stone").unwrap();
        for y in 65..68 {
            world.set_block(8, y, 12, stone);
        }
        let mut state = PlayerState::default();
        state.position = Vec3::new(8.0, 65.0, 8.0);
        state.on_ground = true;
        let input = Input {
            forward: 1.0,
            yaw: Some(0.0),
            ..Default::default()
        };
        for _ in 0..100 {
            tick(&world, &mut state, &input);
        }
        // the player box is 0.6 wide, so it must stop 0.3 short of the wall face
        assert!(
            state.position.z < 11.75,
            "walked through the wall: {}",
            state.position.z
        );
    }

    #[test]
    fn jumping_leaves_the_ground() {
        let world = flat_world(64);
        let mut state = PlayerState::default();
        state.position = Vec3::new(8.0, 65.0, 8.0);
        state.on_ground = true;
        let input = Input {
            jump: true,
            ..Default::default()
        };
        tick(&world, &mut state, &input);
        assert!(state.position.y > 65.0);
    }

    #[test]
    fn yaw_helpers_agree() {
        let from = Vec3::new(0.0, 0.0, 0.0);
        let to = Vec3::new(0.0, 0.0, 10.0);
        assert!((yaw_to(from, to) - 0.0).abs() < 1e-3);
        let (dx, dy, dz) = look_vector(0.0, 0.0);
        assert!((dz - 1.0).abs() < 1e-6 && dx.abs() < 1e-6 && dy.abs() < 1e-6);
    }

    #[test]
    fn yaw_points_at_any_direction() {
        let from = Vec3::new(5.0, 0.0, 5.0);
        for (tx, tz) in [(15.0, 5.0), (-5.0, 5.0), (5.0, -5.0), (-3.0, -9.0), (12.0, 1.0)] {
            let to = Vec3::new(tx, 0.0, tz);
            let yaw = yaw_to(from, to) as f64;
            let (lx, _, lz) = look_vector(yaw as f32, 0.0);
            let (ex, ez) = (to.x - from.x, to.z - from.z);
            let len = (ex * ex + ez * ez).sqrt();
            assert!((lx - ex / len).abs() < 1e-4 && (lz - ez / len).abs() < 1e-4, "target ({tx},{tz}) yaw {yaw}");
        }
    }

    /// An 8×8 stone island at y=4 (top surface y=5) with nothing around it.
    fn island_world() -> World {
        let mut world = World::new(-64, 384);
        world.ensure_chunk(0, 0);
        let stone = BlockTable::get().state_id("stone").unwrap();
        for x in 0..8 {
            for z in 0..8 {
                world.set_block(x, 4, z, stone);
            }
        }
        world
    }

    #[test]
    fn sneaking_stops_at_the_edge() {
        let world = island_world();
        let mut state = PlayerState::default();
        // center of the island, facing +Z (towards the edge at z = 8..9)
        state.position = Vec3::new(4.5, 5.0, 4.5);
        let input = Input {
            forward: 1.0,
            yaw: Some(0.0),
            sneak: true,
            ..Default::default()
        };
        for _ in 0..200 {
            tick(&world, &mut state, &input);
        }
        assert!(
            state.on_ground,
            "fell off while sneaking: pos {:?}",
            state.position
        );
        assert!(
            (state.position.y - 5.0).abs() < 0.01,
            "sneaking fell off: y = {}",
            state.position.y
        );
        // the box front edge is 0.3 from the center; it must not pass the
        // block face at z = 8 (vanilla settles with the box hanging over by
        // at most the shrunken step, so the center stays below ~8.7)
        assert!(
            state.position.z < 8.75,
            "sneaking walked off the edge: z = {}",
            state.position.z
        );
        assert!(
            state.position.z > 5.0,
            "sneaking did not move at all: z = {}",
            state.position.z
        );
    }

    #[test]
    fn walking_off_the_edge_falls() {
        let world = island_world();
        let mut state = PlayerState::default();
        state.position = Vec3::new(4.5, 5.0, 4.5);
        let input = Input {
            forward: 1.0,
            yaw: Some(0.0),
            ..Default::default()
        };
        for _ in 0..150 {
            tick(&world, &mut state, &input);
        }
        assert!(
            state.position.z > 8.0 || state.position.y < 4.5,
            "expected to leave the island: pos {:?}",
            state.position
        );
    }

    #[test]
    fn sneaking_on_open_ground_moves_normally() {
        let world = flat_world(64);
        let mut state = PlayerState::default();
        state.position = Vec3::new(8.0, 65.0, 8.0);
        let input = Input {
            forward: 1.0,
            yaw: Some(0.0),
            sneak: true,
            ..Default::default()
        };
        let start_z = state.position.z;
        for _ in 0..40 {
            tick(&world, &mut state, &input);
        }
        assert!(
            state.position.z - start_z > 0.5,
            "sneaking barely moved: dz = {}",
            state.position.z - start_z
        );
    }
}
