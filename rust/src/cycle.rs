// SPDX-License-Identifier: GPL-3.0-only
//! Detection of flow directions that go in circles.
//!
//! C++ AreaD8 and AreaDinf visit a cell once every cell draining to it is
//! done, and C++ DinfDistDown once every cell it drains to is done, so cells
//! on a cycle are never visited and stay nodata without a message. The
//! commands refuse such input instead.

use std::fmt;

/// Flow directions that contain a cycle, so that contributing area is
/// undefined.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FlowCycle {
    /// D8: `cells` lie on cycles.
    D8 {
        cells: u64,
        /// The first of them in row-major order, as (column, row) from 0.
        first: (usize, usize),
    },
    /// D-infinity: `cells` lie on a cycle or downstream of one.
    Dinf { cells: u64, first: (usize, usize) },
    /// D-infinity distance down: `cells` lie on a cycle or drain into one
    /// without reaching the stream first.
    DinfDistDown { cells: u64, first: (usize, usize) },
}

impl fmt::Display for FlowCycle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::D8 {
                cells,
                first: (column, row),
            } => write!(
                f,
                "the D8 flow directions contain a cycle: {cells} cells drain in circles \
                 (the first at column {column}, row {row}, counted from 0), so their \
                 contributing area is undefined and flow entering them reaches no outlet"
            ),
            Self::Dinf {
                cells,
                first: (column, row),
            } => write!(
                f,
                "the D-infinity flow angles contain a cycle: {cells} cells lie on or \
                 downstream of it (the first at column {column}, row {row}, counted from \
                 0), so their contributing area is undefined"
            ),
            Self::DinfDistDown {
                cells,
                first: (column, row),
            } => write!(
                f,
                "the D-infinity flow angles contain a cycle: {cells} cells lie on it or \
                 drain into it before reaching the stream (the first at column {column}, \
                 row {row}, counted from 0), so their distance down is undefined"
            ),
        }
    }
}

impl std::error::Error for FlowCycle {}

/// The cells on cycles of a graph in which every cell has at most one
/// downstream cell: how many, and the lowest index. `pending` marks the
/// cells an accumulation left unvisited, which include every cycle.
pub(crate) fn find(
    cells: usize,
    pending: impl Fn(usize) -> bool,
    downstream: impl Fn(usize) -> Option<usize>,
) -> Option<(u64, usize)> {
    const ON_PATH: u8 = 1;
    const DONE: u8 = 2;
    let next = |i| downstream(i).filter(|&j| pending(j));
    let mut seen = vec![0u8; cells];
    let mut found: Option<(u64, usize)> = None;
    for start in 0..cells {
        if seen[start] != 0 || !pending(start) {
            continue;
        }
        let mut i = start;
        seen[i] = ON_PATH;
        let end = loop {
            match next(i) {
                Some(j) if seen[j] == 0 => {
                    seen[j] = ON_PATH;
                    i = j;
                }
                end => break end,
            }
        };
        if let Some(closing) = end.filter(|&j| seen[j] == ON_PATH) {
            let (count, first) = found.get_or_insert((0, closing));
            let mut i = closing;
            loop {
                *count += 1;
                *first = (*first).min(i);
                i = next(i).expect("a cycle");
                if i == closing {
                    break;
                }
            }
        }
        let mut path = Some(start);
        while let Some(i) = path.filter(|&i| seen[i] == ON_PATH) {
            seen[i] = DONE;
            path = next(i);
        }
    }
    found
}
