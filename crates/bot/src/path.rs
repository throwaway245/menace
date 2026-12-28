//! Grid pathfinding over the bot's own copy of the world.
//!
//! A node is the block a player's feet occupy. Moves are the four cardinal
//! directions, each of which can be a flat step, a step up (one block, needs
//! headroom) or a drop of up to three blocks. That is enough for walking
//! around terrain, climbing stairs and ledges, and it matches what `physics`
//! can actually do without a vanilla-accurate jump model.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

use menace_world::World;

pub type Cell = (i32, i32, i32);

/// The player fits in a cell when the feet and head blocks are not solid.
fn clear(world: &World, x: i32, y: i32, z: i32) -> bool {
    !world.is_solid(x, y, z) && !world.is_solid(x, y + 1, z)
}

/// A cell a player can stand in: clear, with solid ground underneath.
pub fn standable(world: &World, (x, y, z): Cell) -> bool {
    clear(world, x, y, z) && world.is_solid(x, y - 1, z)
}

/// Find a walkable route from `start` to any cell for which `goal` returns
/// true. `target` steers the search (A* heuristic); it does not have to be a
/// standable cell itself, it just has to be where the goal is.
///
/// Returns the cells to walk through, excluding `start`, or `None` when the
/// search gives up (no route, or more than `max_nodes` expansions).
pub fn find_path(
    world: &World,
    start: Cell,
    target: (f64, f64, f64),
    goal: impl Fn(Cell) -> bool,
    max_nodes: usize,
) -> Option<Vec<Cell>> {
    if goal(start) {
        return Some(Vec::new());
    }

    // Keep the search inside a box around the start; beyond it the cost of
    // exploring is never worth it for a click-to-move order.
    const RADIUS: i32 = 80;
    let heuristic = |c: Cell| -> u32 {
        let dx = (c.0 as f64 + 0.5 - target.0).abs();
        let dz = (c.2 as f64 + 0.5 - target.2).abs();
        let dy = (c.1 as f64 - target.1).abs();
        ((dx + dz + dy) * 10.0) as u32
    };

    let mut open = BinaryHeap::new();
    let mut best_cost: HashMap<Cell, u32> = HashMap::new();
    let mut came_from: HashMap<Cell, Cell> = HashMap::new();
    best_cost.insert(start, 0);
    open.push(Reverse((heuristic(start), 0u32, start)));

    let mut expanded = 0usize;
    while let Some(Reverse((_, cost, cell))) = open.pop() {
        if best_cost.get(&cell).is_some_and(|&c| cost > c) {
            continue; // stale heap entry
        }
        if goal(cell) {
            return Some(rebuild(&came_from, start, cell));
        }
        expanded += 1;
        if expanded > max_nodes {
            return None;
        }

        let (x, y, z) = cell;
        for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
            let (nx, nz) = (x + dx, z + dz);
            if (nx - start.0).abs() > RADIUS || (nz - start.2).abs() > RADIUS {
                continue;
            }
            // Stepping up needs a free block above the current head height.
            let headroom = !world.is_solid(x, y + 2, z);
            for dy in [1, 0, -1, -2, -3] {
                if dy > 0 && !headroom {
                    continue;
                }
                let next = (nx, y + dy, nz);
                if !standable(world, next) {
                    continue;
                }
                // Moving up a block costs a little more than walking flat, so
                // paths prefer stairs-free ground when there is a choice.
                let step_cost = if dy > 0 { 12 } else { 10 };
                let next_cost = cost + step_cost;
                if best_cost.get(&next).is_none_or(|&c| next_cost < c) {
                    best_cost.insert(next, next_cost);
                    came_from.insert(next, cell);
                    open.push(Reverse((next_cost + heuristic(next), next_cost, next)));
                }
                break; // only the highest valid level in this column
            }
        }
    }
    None
}

fn rebuild(came_from: &HashMap<Cell, Cell>, start: Cell, end: Cell) -> Vec<Cell> {
    let mut path = vec![end];
    let mut cur = end;
    while cur != start {
        cur = came_from[&cur];
        if cur != start {
            path.push(cur);
        }
    }
    path.reverse();
    path
}

#[cfg(test)]
mod tests {
    use super::*;
    use menace_world::BlockTable;

    /// A stone floor at y=63 covering x,z in -20..20.
    fn floor_world() -> (World, u16) {
        let stone = BlockTable::get().state_id("minecraft:stone").expect("stone");
        let mut w = World::new(-64, 384);
        for cx in -2..=2 {
            for cz in -2..=2 {
                w.ensure_chunk(cx, cz);
            }
        }
        for x in -20..20 {
            for z in -20..20 {
                w.set_block(x, 63, z, stone);
            }
        }
        (w, stone)
    }

    #[test]
    fn straight_line_on_flat_ground() {
        let (w, _) = floor_world();
        let path = find_path(&w, (0, 64, 0), (5.0, 64.0, 0.0), |c| c == (5, 64, 0), 5000).unwrap();
        assert_eq!(path.len(), 5);
        assert_eq!(*path.last().unwrap(), (5, 64, 0));
    }

    #[test]
    fn detours_around_a_wall() {
        let (mut w, stone) = floor_world();
        for z in -3..=3 {
            w.set_block(2, 64, z, stone);
            w.set_block(2, 65, z, stone);
        }
        let path = find_path(&w, (0, 64, 0), (4.0, 64.0, 0.0), |c| c == (4, 64, 0), 5000).unwrap();
        assert_eq!(*path.last().unwrap(), (4, 64, 0));
        assert!(path.iter().all(|&(x, _, z)| !(x == 2 && (-3..=3).contains(&z))));
        assert!(path.len() > 4);
    }

    #[test]
    fn climbs_a_single_block_step() {
        let (mut w, stone) = floor_world();
        w.set_block(3, 64, 0, stone);
        let path = find_path(&w, (0, 64, 0), (5.0, 64.0, 0.0), |c| c == (5, 64, 0), 5000).unwrap();
        assert!(path.contains(&(3, 65, 0)), "path should climb onto the step: {path:?}");
    }

    #[test]
    fn gives_up_when_unreachable() {
        let (mut w, stone) = floor_world();
        // a two-high wall across the whole floor: no way round, no way over
        for z in -20..20 {
            w.set_block(2, 64, z, stone);
            w.set_block(2, 65, z, stone);
        }
        assert!(find_path(&w, (0, 64, 0), (4.0, 64.0, 0.0), |c| c == (4, 64, 0), 5000).is_none());
    }
}
