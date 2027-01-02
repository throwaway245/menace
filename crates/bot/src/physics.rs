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
/// Terminal horizontal speeds in blocks/tick (vanilla: 4.32 m/s walking,
/// 5.61 m/s sprinting, 1.31 m/s sneaking at 20 ticks/s).  These are *not*
/// the 0.1/0.13 movement-speed attributes: the lerp towards the wanted
/// velocity below settles on the wanted value, so the constant has to be
/// the speed the player actually moves at.  (With the attribute values
/// here the player used to crawl at ~1.6 m/s and the server's own movement
/// simulation disagreed with the claimed positions.)
pub const WALK_SPEED: f64 = 0.2158;
pub const SPRINT_SPEED: f64 = 0.2806;
pub const SNEAK_SPEED: f64 = 0.0655;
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

    // Terminal speeds scale with the server-granted movement-speed
    // attribute (0.1 = vanilla walk 0.2158 blocks/tick; sprint is a
    // further x1.3 in vanilla's own formula, baked into the constants).
    let attr_scale = if state.movement_speed > 0.0 && state.movement_speed.is_finite() {
        state.movement_speed / 0.1
    } else {
        1.0
    };
    let fly_scale = if state.flying_speed > 0.0 && state.flying_speed.is_finite() {
        state.flying_speed / 0.05
    } else {
        1.0
    };
    let speed = if state.flying {
        FLY_SPEED * fly_scale
    } else if input.sneak {
        SNEAK_SPEED * attr_scale
    } else if input.sprint {
        SPRINT_SPEED * attr_scale
    } else {
        WALK_SPEED * attr_scale
    };
    let speed = speed * if in_water { 0.5 } else { 1.0 };

    let yaw_rad = (state.yaw as f64).to_radians();
    let (sin, cos) = (yaw_rad.sin(), yaw_rad.cos());
    // `Input::strafe` is positive to the *right* (D key).  The look
    // direction at yaw is (-sin, cos) in (x, z), so the right-hand
    // direction is (-cos, -sin): facing south (yaw 0, +Z) the right hand
    // points west (-X).  Vanilla's `moveRelative` formula uses a
    // left-positive impulse, which is why this is easy to get backwards —
    // the sign here used to be mirrored, so D strafed screen-left and the
    // server saw the player drift away from where the camera pointed.
    let want_x = (-forward * sin - strafe * cos) * speed;
    let want_z = (forward * cos - strafe * sin) * speed;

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

        // A jump sets the vertical velocity *now*, and this tick's move
        // below uses it whole — vanilla applies gravity after integrating.
        // Applying gravity pre-move (the old order) shaved the first
        // 0.42-block step off the arc, capping the jump at ~0.83 blocks:
        // enough to look like a jump, never enough to land on a full
        // block (vanilla reaches ~1.25).
        if !in_water && input.jump && state.on_ground {
            state.velocity.y = JUMP_VELOCITY;
            state.on_ground = false;
            if input.sprint {
                state.velocity.x += -sin * 0.2;
                state.velocity.z += cos * 0.2;
            }
        }
    }

    // --- integrate with swept collision, one axis at a time
    state.on_ground = false;
    move_y(world, state, state.velocity.y);
    move_horizontal(world, state, state.velocity.x, state.velocity.z);

    // Gravity and drag update the velocity for the *next* tick's move
    // (see the jump note above).  Landing already zeroed the velocity.
    if !state.flying {
        if in_water {
            state.velocity.y += if input.jump { 0.04 } else { -0.02 };
            state.velocity.y *= 0.9;
            state.velocity.x *= 0.95;
            state.velocity.z *= 0.95;
        } else if !state.on_ground {
            state.velocity.y = (state.velocity.y - GRAVITY) * DRAG;
        }
    }

    // No extra ground friction after the move: the lerp towards `want`
    // already decays the velocity when input stops, and multiplying by
    // 0.6 again after every grounded tick (the old code) capped the
    // terminal speed at ~37% of the wanted value.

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

/// Vanilla's `maxUpStep` is 0.6 blocks: the server will step the player
/// onto a slab (0.5), snow layer or carpet, but *not* onto a full block —
/// that takes a jump.  The old code also tried a 1.0 step and accepted it
/// whenever the raised box was collision-free, which happily popped the
/// player onto the top of any one-block rise (or the edge of a two-block
/// wall) in mid-air.  The server's own move, with its 0.6 step, stopped
/// before the wall, so it answered every such tick with a
/// `Synchronize Player Position` correction — the constant
/// teleported-back rubber-banding.  Now: only surfaces at most 0.6 above
/// the feet, only where the raised box both fits and has support below.
fn try_step_up(world: &World, state: &PlayerState, intended: Vec3) -> Option<Vec3> {
    let half = PLAYER_WIDTH / 2.0;
    let (min_x, max_x) = (intended.x - half, intended.x + half);
    let (min_z, max_z) = (intended.z - half, intended.z + half);
    let feet_y = state.position.y;

    // Candidate step heights are the tops of the collision boxes the
    // intended footprint overlaps, within step range above the feet.
    let mut heights: Vec<f64> = Vec::new();
    let x0 = min_x.floor() as i32;
    let x1 = (max_x - 1e-7).floor() as i32;
    let z0 = min_z.floor() as i32;
    let z1 = (max_z - 1e-7).floor() as i32;
    let y0 = feet_y.floor() as i32;
    let y1 = (feet_y + MAX_UP_STEP).floor() as i32;
    for bx in x0..=x1 {
        for bz in z0..=z1 {
            for by in y0..=y1 {
                let Some(boxes) = world.collision_boxes(bx, by, bz) else {
                    continue;
                };
                for b in boxes {
                    // the box must actually overlap the footprint in XZ
                    if (b[3] as f64) <= min_x || (b[0] as f64) >= max_x || (b[5] as f64) <= min_z || (b[2] as f64) >= max_z {
                        continue;
                    }
                    let step = b[4] as f64 - feet_y;
                    if step > 1e-9 && step <= MAX_UP_STEP + 1e-9 {
                        heights.push(step);
                    }
                }
            }
        }
    }
    heights.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
    heights.dedup_by(|a, b| (*a - *b).abs() < 1e-9);
    for height in heights {
        let candidate = Vec3::new(intended.x, feet_y + height, intended.z);
        if !collides(world, candidate) && collides_below(world, candidate) {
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
    fn single_blocks_are_not_auto_stepped() {
        // Vanilla's maxUpStep is 0.6: a full block needs a jump.  Auto-
        // stepping it (the old behaviour) is exactly what the server
        // corrected every tick, rubber-banding the player.
        let mut world = flat_world(64);
        let stone = BlockTable::get().state_id("stone").unwrap();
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
        assert!(
            state.position.z < 11.75,
            "walked into/through the block without jumping: z = {}",
            state.position.z
        );
        assert!(
            (max_y - 65.0).abs() < 0.05,
            "rose onto the block without jumping: max_y = {max_y}"
        );
    }

    #[test]
    fn jumping_climbs_a_single_block() {
        let mut world = flat_world(64);
        let stone = BlockTable::get().state_id("stone").unwrap();
        world.set_block(8, 65, 12, stone);
        let mut state = PlayerState::default();
        state.position = Vec3::new(8.0, 65.0, 8.0);
        state.on_ground = true;
        let input = Input {
            forward: 1.0,
            yaw: Some(0.0),
            jump: true,
            ..Default::default()
        };
        let mut max_y = 0.0f64;
        for _ in 0..120 {
            tick(&world, &mut state, &input);
            max_y = max_y.max(state.position.y);
        }
        assert!(
            state.position.z > 12.6,
            "did not jump onto/past the block: z = {}",
            state.position.z
        );
        assert!(max_y > 65.6, "did not climb the block: max y = {max_y}");
    }

    #[test]
    fn slabs_are_auto_stepped() {
        // 0.5-high surfaces are within vanilla's 0.6 step height.
        let mut world = flat_world(64);
        // `state_id` returns the *first* state of a name, which for slabs
        // is a top (upside-down) one; probe for a bottom slab instead.
        let table = BlockTable::get();
        let slab = (0..table.len() as u32)
            .map(|id| id as u16)
            .find(|&id| {
                table.name(id) == "oak_slab" && !table.state(id).is_top_half()
            })
            .expect("a bottom oak_slab state");
        world.set_block(8, 65, 12, slab);
        let boxes = world.collision_boxes(8, 65, 12).expect("slab collision");
        assert_eq!(boxes[0][4], 65.5, "expected a bottom slab");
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
        assert!(
            state.position.z > 12.6,
            "did not walk over the slab: z = {}",
            state.position.z
        );
        assert!(
            max_y > 65.3,
            "did not step up onto the slab: max y = {max_y}"
        );
    }

    #[test]
    fn strafe_right_is_screen_right() {
        // Facing south (yaw 0, +Z), the right hand points west (-X):
        // strafe +1 (D) must decrease x, strafe -1 (A) increase it.
        let world = flat_world(64);
        for (strafe, expect_decrease) in [(1.0f32, true), (-1.0f32, false)] {
            let mut state = PlayerState::default();
            state.position = Vec3::new(8.0, 65.0, 8.0);
            state.on_ground = true;
            let input = Input {
                strafe,
                yaw: Some(0.0),
                ..Default::default()
            };
            for _ in 0..20 {
                tick(&world, &mut state, &input);
            }
            if expect_decrease {
                assert!(state.position.x < 7.0, "D moved east, x = {}", state.position.x);
            } else {
                assert!(state.position.x > 9.0, "A moved west, x = {}", state.position.x);
            }
            assert!((state.position.z - 8.0).abs() < 0.5, "drifted in z: {}", state.position.z);
        }
    }

    #[test]
    fn terminal_speeds_match_vanilla() {
        // 40 ticks (2 s) of walking should cover ~4.3 blocks, sprinting
        // ~5.6, sneaking ~1.3 — not the old crawl at a third of that.
        let world = flat_world(64);
        let distance = |input: Input| {
            let mut state = PlayerState::default();
            state.position = Vec3::new(8.0, 65.0, 8.0);
            state.on_ground = true;
            for _ in 0..40 {
                tick(&world, &mut state, &input);
            }
            (state.position.z - 8.0).abs()
        };
        let walk = distance(Input { forward: 1.0, yaw: Some(0.0), ..Default::default() });
        let sprint = distance(Input { forward: 1.0, sprint: true, yaw: Some(0.0), ..Default::default() });
        let sneak = distance(Input { forward: 1.0, sneak: true, yaw: Some(0.0), ..Default::default() });
        assert!(walk > 3.5 && walk < 9.5, "walk distance {walk}");
        assert!(sprint > walk * 1.15, "sprint {sprint} not faster than walk {walk}");
        assert!(sneak > 1.0 && sneak < walk * 0.6, "sneak distance {speak}", speak = sneak);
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
