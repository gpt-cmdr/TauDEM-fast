// SPDX-License-Identifier: GPL-3.0-only

use taudem_fast::{
    DIRECTION_NODATA as ND, Grid,
    streamnet::{
        StreamGeometry, StreamNetwork, StreamOptions, StreamSample, WATERSHED_NODATA, stream_cells,
        streamnet, write_tree_and_coords,
    },
};

fn solve(
    grid: Grid,
    cells: &[(usize, u8)],
    ranks: u32,
    single: bool,
    outlets: &[(usize, i32)],
) -> StreamNetwork {
    let mut directions = vec![ND; grid.cells()];
    let mut source = vec![0; grid.cells()];
    for &(cell, direction) in cells {
        directions[cell] = direction;
        source[cell] = 1;
    }
    directions[0] = 1;
    let samples: Vec<_> = stream_cells(&directions, &source)
        .map(|i| StreamSample {
            cell: i as u32,
            elevation: 10.0,
            area: 1.0,
            outlet_id: outlets
                .iter()
                .find_map(|&(cell, id)| (cell == i).then_some(id)),
        })
        .collect();
    streamnet(
        grid,
        &directions,
        &source,
        &samples,
        StreamOptions {
            ranks,
            single_watershed: single,
            geometry: StreamGeometry {
                transform: [100.0, 2.0, 0.0, 200.0, 0.0, -3.0],
                geographic: false,
            },
            spacing: &[(2.0, 3.0)],
            cell_area: 6.0,
        },
    )
    .unwrap()
}

#[test]
fn rank_fifo_upward_rotation_and_terminal_migration() {
    let grid = Grid::new(9, 12).unwrap();
    let at = |x: usize, y: usize| x + y * 9;
    let cells = [
        (at(1, 4), 3), // up A, first link on rank 1
        (at(3, 5), 3),
        (at(3, 4), 3), // up C, second link, but crosses after B
        (at(5, 7), 7), // down B, lands on rank 2 background
        (at(1, 3), 5),
        (at(3, 3), 1),
    ];
    let result = solve(grid, &cells, 3, false, &[]);
    assert_eq!(
        result.links.iter().map(|l| l.id).collect::<Vec<_>>(),
        [1, 4, 7]
    );
    assert_eq!(result.links[0].coords.len(), 2);
    assert_eq!(result.links[1].coords.len(), 3);
    assert_eq!(result.links[2].coords.len(), 2);
    assert_eq!(result.labels[at(5, 7)], 7);
    assert_eq!(result.labels[at(5, 8)], WATERSHED_NODATA);
    assert_eq!(result.order[at(5, 8)], 0);
}

#[test]
fn five_inflow_merge_uses_cpp_slots_and_emits_degenerate_links() {
    let grid = Grid::new(5, 5).unwrap();
    let cells = [(7, 7), (11, 1), (13, 5), (16, 2), (18, 4), (12, 7)];
    let result = solve(grid, &cells, 1, false, &[]);
    let links = &result.links;
    assert_eq!(links[0].id, 8);
    assert_eq!(links[0].upstream, [7, 2]);
    assert_eq!(links[1].upstream, [6, 0]);
    assert_eq!(links[2].upstream, [5, 1]);
    assert_eq!(links[3].upstream, [4, 3]);
    assert_eq!(links[0].magnitude, 5);
    assert_eq!(links[0].order, 2);
    assert_eq!(links[0].coords.len(), 2);
    assert_eq!(links[0].metrics.length, 0.0);
    assert_eq!(result.labels[12], 8);
    assert_eq!(result.order[12], 2);
    let mut tree = Vec::new();
    let mut coords = Vec::new();
    write_tree_and_coords(&mut tree, &mut coords, links).unwrap();
    assert_eq!(
        String::from_utf8(tree).unwrap().lines().next(),
        Some("\t8\t0\t1\t-1\t7\t2\t2\t-1\t5")
    );
    assert_eq!(
        String::from_utf8(coords).unwrap().lines().next(),
        Some("\t105.000000\t192.500000\t0.000000\t10.000000\t6.000000")
    );
}

#[test]
fn outlet_junction_labels_the_ending_link_and_single_watershed_flattens_labels() {
    let grid = Grid::new(5, 2).unwrap();
    let cells = [(1, 1), (2, 1), (3, 1)];
    let result = solve(grid, &cells, 1, false, &[(2, 29)]);
    assert_eq!(&result.labels[..5], &[0, 0, 0, 1, WATERSHED_NODATA]);
    assert_eq!(result.links[0].upstream, [0, -1]);
    assert_eq!(result.links[1].outlet_id, 29);
    assert_eq!(result.links[1].downstream, 1);
    assert_eq!(
        result.links[0].polyline().collect::<Vec<_>>(),
        [(107.0, 198.5), (105.0, 198.5)]
    );
    let single = solve(grid, &cells, 1, true, &[(2, 29)]);
    assert_eq!(&single.labels[..5], &[1, 1, 1, 1, WATERSHED_NODATA]);
    assert_eq!(single.links[1].id, 0);
}

#[test]
fn coordinate_decimal_ties_follow_the_platform_reference() {
    let mut network = solve(Grid::new(2, 1).unwrap(), &[(1, 1)], 1, false, &[]);
    for p in &mut network.links[0].coords {
        p.elevation = -0.0078125;
        p.distance_to_outlet = 6788.0078125_f64 as f32;
    }
    let mut coords = Vec::new();
    write_tree_and_coords(std::io::sink(), &mut coords, &network.links).unwrap();
    let expected = if cfg!(windows) {
        "\t6788.007813\t-0.007813\t"
    } else {
        "\t6788.007812\t-0.007812\t"
    };
    assert!(
        String::from_utf8(coords)
            .unwrap()
            .lines()
            .all(|line| line.contains(expected))
    );
}

#[test]
fn one_row_rank_enqueues_a_confluence_from_both_borders() {
    let grid = Grid::new(5, 5).unwrap();
    let network = solve(grid, &[(7, 7), (12, 1), (17, 3)], 5, false, &[]);
    assert_eq!(
        network.links.iter().map(|l| l.id).collect::<Vec<_>>(),
        [7, 2, 3, 1]
    );
    assert_eq!(network.links[0].outlet_id, 2);
    assert_eq!(network.links[0].coords[0].distance_to_outlet, 2.0);
    assert_eq!(network.links[2].downstream, 7);
    assert_eq!(network.links[2].coords.len(), 3);
    assert_eq!(network.labels[12], 7);
}
