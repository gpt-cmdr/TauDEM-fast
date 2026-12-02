// SPDX-License-Identifier: GPL-3.0-only

use super::{LinkMetrics, NONE, Node, StreamCoord, StreamLink, StreamOptions};
use crate::{DY, Grid, OPPOSITE};
use std::collections::{BTreeMap, VecDeque};

#[derive(Default)]
struct LinkSet {
    head: Option<u32>,
    created: u32,
}

struct Entry {
    link: StreamLink,
    previous: Option<u32>,
    next: Option<u32>,
}

impl LinkSet {
    fn prepend(&mut self, links: &mut [Entry], link: u32) {
        if let Some(head) = self.head {
            links[head as usize].previous = Some(link);
        }
        links[link as usize].previous = None;
        links[link as usize].next = self.head.replace(link);
    }

    fn remove(&mut self, links: &mut [Entry], link: u32) {
        let Entry { previous, next, .. } = links[link as usize];
        if let Some(previous) = previous {
            links[previous as usize].next = next;
        } else {
            self.head = next;
        }
        if let Some(next) = next {
            links[next as usize].previous = previous;
        }
    }

    fn create(
        &mut self,
        links: &mut Vec<Entry>,
        rank: u32,
        ranks: u32,
        point: StreamCoord,
        upstream: [u32; 2],
        order: i16,
    ) -> Result<u32, String> {
        let id = i32::try_from(u64::from(rank) + u64::from(self.created) * u64::from(ranks))
            .map_err(|_| "emulated StreamNet link number exceeds Int32")?;
        let id_of = |link| {
            if link == NONE {
                -1
            } else {
                links[link as usize].link.id
            }
        };
        let magnitude_of = |link| {
            if link == NONE {
                0
            } else {
                links[link as usize].link.magnitude
            }
        };
        let magnitude = (magnitude_of(upstream[0]) + magnitude_of(upstream[1])).max(1);
        let index = links.len() as u32;
        links.push(Entry {
            link: StreamLink {
                id,
                downstream: -1,
                upstream: upstream.map(id_of),
                order,
                magnitude,
                outlet_id: -1,
                coords: vec![point],
                metrics: LinkMetrics::default(),
            },
            previous: None,
            next: None,
        });
        self.prepend(links, index);
        self.created += 1;
        Ok(index)
    }
}

#[derive(Clone, Copy)]
struct Transfer {
    from: usize,
    to: usize,
    source: u32,
    destination: u32,
    link: u32,
}

#[derive(Default)]
struct Strip {
    links: LinkSet,
    ready: VecDeque<u32>,
    down: Vec<Transfer>,
    up: Vec<Transfer>,
    // Upward entries skipped before the final downward send end up at the
    // back of the C++ linkQ. Record that rotation without moving the entries.
    skipped_up: usize,
}

pub(super) fn emulate(
    grid: Grid,
    nodes: &mut [Node],
    options: StreamOptions<'_>,
    mut seed_cell: impl FnMut(usize, usize, i32, i16),
) -> Result<Vec<StreamLink>, String> {
    let ranks = options.ranks as usize;
    let strip_height = grid.height() / ranks;
    let populated = if strip_height == 0 { 1 } else { ranks };
    let first_rank = ranks - populated;
    let rank_of = |row: usize| (row / strip_height.max(1)).min(populated - 1);
    let mut strips = BTreeMap::<usize, Strip>::new();
    for (i, node) in nodes.iter().enumerate() {
        if node.pending == 0 {
            strips
                .entry(rank_of(node.cell / grid.width()))
                .or_default()
                .ready
                .push_back(i as u32);
        }
    }
    let mut links = Vec::new();
    let mut down = Vec::new();
    let mut up = Vec::new();
    let mut boundary_ready = Vec::new();
    let mut active: Vec<_> = strips.keys().copied().collect();
    while !active.is_empty() {
        for rank in active.drain(..) {
            let strip = strips.get_mut(&rank).expect("active strip exists");
            while let Some(i) = strip.ready.pop_front() {
                let node = &nodes[i as usize];
                let cell = node.cell;
                let row = cell / grid.width();
                let code = usize::from(node.direction);
                let inflows =
                    upstream_links(node, nodes, |cell| rank_of(cell / grid.width()) == rank);
                let (link, seed) = process(
                    &mut strip.links,
                    &mut links,
                    node,
                    inflows,
                    ((rank + first_rank) as u32, options.ranks),
                    node.terminal,
                )?;
                let label = if options.single_watershed {
                    1
                } else {
                    links[seed as usize].link.id
                };
                seed_cell(i as usize, cell, label, links[link as usize].link.order);
                let downstream = nodes[i as usize].downstream;
                nodes[i as usize].link = link;

                // C++ queues sends whenever the direction leaves the strip,
                // even for a terminal aimed at an off-stream or inaccessible cell.
                let dest = row
                    .checked_add_signed(DY[code])
                    .filter(|&row| row < grid.height())
                    .map_or(rank, rank_of);
                if dest == rank {
                    if downstream != NONE && decrement(nodes, downstream) {
                        strip.ready.push_back(downstream);
                    }
                } else {
                    let send = Transfer {
                        from: rank,
                        to: dest,
                        source: i,
                        destination: downstream,
                        link,
                    };
                    if dest > rank {
                        strip.down.push(send);
                        strip.skipped_up = strip.up.len();
                    } else {
                        strip.up.push(send);
                    }
                }
            }
            down.append(&mut strip.down);
            strip.up.rotate_left(strip.skipped_up);
            up.append(&mut strip.up);
            strip.skipped_up = 0;
        }
        for send in down.drain(..).chain(up.drain(..)) {
            strips
                .get_mut(&send.from)
                .expect("sending strip exists")
                .links
                .remove(&mut links, send.link);
            strips
                .entry(send.to)
                .or_default()
                .links
                .prepend(&mut links, send.link);
            let sender = &mut nodes[send.source as usize];
            sender.border_link = sender.link;
            if send.destination != NONE {
                let node = &mut nodes[send.destination as usize];
                node.pending -= 1;
                // Columns first, then top before bottom. TauDEM checks both
                // edges independently, including when they are the same row.
                boundary_ready.push((
                    send.to,
                    node.cell % grid.width(),
                    node.cell,
                    send.from,
                    send.destination,
                ));
            }
        }
        boundary_ready.sort_unstable();
        boundary_ready.dedup();
        for (rank, _, _, _, node) in boundary_ready.drain(..) {
            if nodes[node as usize].pending != 0 {
                continue;
            }
            let ready = &mut strips.get_mut(&rank).expect("receiving strip exists").ready;
            if ready.is_empty() {
                active.push(rank);
            }
            ready.push_back(node);
        }
    }

    let mut emitted = Vec::with_capacity(links.len());
    for strip in strips.into_values() {
        let mut cursor = strip.links.head;
        while let Some(index) = cursor {
            let entry = &mut links[index as usize];
            cursor = entry.next;
            entry.link.metrics = LinkMetrics::from_coords(&entry.link.coords, options.geometry);
            emitted.push(StreamLink {
                coords: std::mem::take(&mut entry.link.coords),
                ..entry.link
            });
        }
    }
    Ok(emitted)
}

fn decrement(nodes: &mut [Node], index: u32) -> bool {
    let pending = &mut nodes[index as usize].pending;
    *pending -= 1;
    *pending == 0
}

fn upstream_links(node: &Node, nodes: &[Node], is_local: impl Fn(usize) -> bool) -> [u32; 8] {
    let mut neighbors = [NONE; 8];
    let mut incoming = node.first_inflow;
    while incoming != NONE {
        let inflow = &nodes[incoming as usize];
        let slot = OPPOSITE[usize::from(inflow.direction)] as usize - 1;
        neighbors[slot] = if is_local(inflow.cell) {
            inflow.link
        } else {
            inflow.border_link
        };
        incoming = inflow.next_inflow;
    }
    neighbors
}

fn process(
    set: &mut LinkSet,
    links: &mut Vec<Entry>,
    node: &Node,
    neighbors: [u32; 8],
    (rank, ranks): (u32, u32),
    terminal: bool,
) -> Result<(u32, u32), String> {
    let mut tributaries = [NONE; 8];
    let mut count = 0;
    for link in neighbors.into_iter().filter(|&link| link != NONE) {
        tributaries[count] = link;
        count += 1;
    }
    let inflows = &mut tributaries[..count];
    let mut point = node.point;
    let mut outlet = node.outlet_id;
    if node.link != NONE {
        // On the second visit to a one-row confluence, C++ reads the
        // previous link ID and order from the same grids as outlet IDs
        // and distances. Preserve that reprocessing behavior.
        let previous = &links[node.link as usize].link;
        outlet = Some(previous.id);
        point.distance_to_outlet = f32::from(previous.order);
    }
    let mut link = match inflows {
        [] => set.create(links, rank, ranks, point, [NONE; 2], 1)?,
        [only] => {
            links[*only as usize].link.coords.push(point);
            *only
        }
        _ => {
            // TauDEM does precisely two stable bubble passes, moving the
            // largest orders to the end and leaving the remaining slots as-is.
            for _ in 0..2 {
                for i in 0..count - 1 {
                    if links[inflows[i] as usize].link.order
                        > links[inflows[i + 1] as usize].link.order
                    {
                        inflows.swap(i, i + 1);
                    }
                }
            }
            let mut upstream = inflows.iter().rev().copied();
            let first = upstream.next().unwrap();
            let second = upstream.next().unwrap();
            let best = links[first as usize].link.order;
            let order = best + i16::from(best == links[second as usize].link.order);
            let mut merged = first;
            for next in std::iter::once(second).chain(upstream) {
                let pair = [merged, next];
                merged = set.create(links, rank, ranks, point, pair, order)?;
                let id = links[merged as usize].link.id;
                for prior in pair {
                    links[prior as usize].link.coords.push(point);
                    links[prior as usize].link.downstream = id;
                }
            }
            merged
        }
    };
    let seed = link;
    if (terminal || outlet.is_some()) && count != 1 {
        links[link as usize].link.coords.push(point);
    }
    if let Some(outlet) = outlet {
        links[link as usize].link.outlet_id = outlet;
        if !terminal {
            let order = links[link as usize].link.order;
            link = set.create(links, rank, ranks, point, [seed, NONE], order)?;
            links[seed as usize].link.downstream = links[link as usize].link.id;
        }
    }
    Ok((link, seed))
}
