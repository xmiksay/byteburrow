use super::*;

fn b(x: f32) -> BBox {
    BBox {
        x,
        y: 0.2,
        w: 0.25,
        h: 0.4,
    }
}

#[test]
fn echoed_faces_pair_by_position() {
    let stored = [b(0.05), b(0.35)];
    assert_eq!(pair(&stored, &stored), Some(vec![0, 1]));
}

#[test]
fn reordered_faces_pair_by_overlap() {
    let stored = [b(0.05), b(0.35), b(0.65)];
    // The worker's own detection: same faces, slightly off, other order.
    let returned = [b(0.66), b(0.04), b(0.36)];
    assert_eq!(pair(&stored, &returned), Some(vec![2, 0, 1]));
}

#[test]
fn faces_that_do_not_pair_one_to_one_are_a_mismatch() {
    let stored = [b(0.05), b(0.35)];
    assert_eq!(pair(&stored, &[b(0.05)]), None, "count");
    assert_eq!(pair(&stored, &[b(0.05), b(0.7)]), None, "no overlap");
    assert_eq!(pair(&stored, &[b(0.05), b(0.06)]), None, "taken twice");
    // A box overlapping two stored ones (≥ 0.5 each) is ambiguous.
    let wide = BBox {
        x: 0.0,
        y: 0.2,
        w: 0.3,
        h: 0.4,
    };
    let close = [b(0.0), b(0.05)];
    assert!(wide.iou(&close[0]) >= PAIR_IOU && wide.iou(&close[1]) >= PAIR_IOU);
    assert_eq!(pair(&close, &[wide, b(0.05)]), None, "ambiguous");
}
