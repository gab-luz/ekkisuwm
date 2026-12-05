//! Tiling layouts: Hyprland's dwindle (default) and master.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn right(self) -> i32 {
        self.x + self.w
    }
    pub fn bottom(self) -> i32 {
        self.y + self.h
    }
    pub fn inset(self, d: i32) -> Rect {
        Rect { x: self.x + d, y: self.y + d, w: (self.w - 2 * d).max(1), h: (self.h - 2 * d).max(1) }
    }
    pub fn contains(self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }
    pub fn center(self) -> (i32, i32) {
        (self.x + self.w / 2, self.y + self.h / 2)
    }
    pub fn f(self) -> (f32, f32, f32, f32) {
        (self.x as f32, self.y as f32, self.w as f32, self.h as f32)
    }
}

#[derive(Clone, Debug)]
enum Node {
    Leaf(u32),
    Split {
        /// Some(true) = side by side, Some(false) = stacked, None = by aspect.
        side_by_side: Option<bool>,
        ratio: f32,
        a: Box<Node>,
        b: Box<Node>,
    },
}

/// One dwindle tree per workspace.
#[derive(Clone, Debug, Default)]
pub struct Dwindle {
    root: Option<Node>,
}

const MIN_RATIO: f32 = 0.1;

impl Dwindle {
    pub fn ids(&self) -> Vec<u32> {
        fn walk(n: &Node, out: &mut Vec<u32>) {
            match n {
                Node::Leaf(id) => out.push(*id),
                Node::Split { a, b, .. } => {
                    walk(a, out);
                    walk(b, out);
                }
            }
        }
        let mut out = Vec::new();
        if let Some(r) = &self.root {
            walk(r, &mut out);
        }
        out
    }

    pub fn contains(&self, id: u32) -> bool {
        self.ids().contains(&id)
    }

    /// Split `target`'s tile (or the last tile) and put `id` in the new half.
    /// `area` is the tile being split, used to fix the orientation like
    /// Hyprland's preserve_split.
    pub fn insert(&mut self, id: u32, target: Option<u32>, rects: &[(u32, Rect)], preserve: bool) {
        if self.contains(id) {
            return;
        }
        let Some(root) = self.root.take() else {
            self.root = Some(Node::Leaf(id));
            return;
        };
        let ids = {
            let mut v = Vec::new();
            fn walk(n: &Node, out: &mut Vec<u32>) {
                match n {
                    Node::Leaf(id) => out.push(*id),
                    Node::Split { a, b, .. } => {
                        walk(a, out);
                        walk(b, out);
                    }
                }
            }
            walk(&root, &mut v);
            v
        };
        let target = target.filter(|t| ids.contains(t)).unwrap_or(*ids.last().unwrap());
        let area = rects.iter().find(|(i, _)| *i == target).map(|(_, r)| *r);
        let orientation = if preserve { area.map(|r| r.w >= r.h) } else { None };
        fn place(n: Node, target: u32, id: u32, orientation: Option<bool>) -> Node {
            match n {
                Node::Leaf(t) if t == target => Node::Split {
                    side_by_side: orientation,
                    ratio: 0.5,
                    a: Box::new(Node::Leaf(t)),
                    b: Box::new(Node::Leaf(id)),
                },
                Node::Split { side_by_side, ratio, a, b } => Node::Split {
                    side_by_side,
                    ratio,
                    a: Box::new(place(*a, target, id, orientation)),
                    b: Box::new(place(*b, target, id, orientation)),
                },
                leaf => leaf,
            }
        }
        self.root = Some(place(root, target, id, orientation));
    }

    pub fn remove(&mut self, id: u32) {
        fn take(n: Node, id: u32) -> Option<Node> {
            match n {
                Node::Leaf(t) if t == id => None,
                Node::Split { side_by_side, ratio, a, b } => match (take(*a, id), take(*b, id)) {
                    (Some(a), Some(b)) => Some(Node::Split { side_by_side, ratio, a: Box::new(a), b: Box::new(b) }),
                    (Some(only), None) | (None, Some(only)) => Some(only),
                    (None, None) => None,
                },
                leaf => Some(leaf),
            }
        }
        if let Some(root) = self.root.take() {
            self.root = take(root, id);
        }
    }

    /// Flip the split that directly contains `id`.
    pub fn toggle_split(&mut self, id: u32, rects: &[(u32, Rect)]) {
        fn flip(n: &mut Node, id: u32, current: bool) -> bool {
            if let Node::Split { side_by_side, a, b, .. } = n {
                let direct = matches!(**a, Node::Leaf(t) if t == id) || matches!(**b, Node::Leaf(t) if t == id);
                if direct {
                    *side_by_side = Some(!side_by_side.unwrap_or(current));
                    return true;
                }
                return flip(a, id, current) || flip(b, id, current);
            }
            false
        }
        // Current orientation: are id and its sibling side by side right now?
        let mine = rects.iter().find(|(i, _)| *i == id).map(|(_, r)| *r);
        let current = mine.map(|r| {
            rects.iter().any(|(i, o)| *i != id && (o.y == r.y && o.h == r.h))
        });
        if let Some(root) = &mut self.root {
            flip(root, id, current.unwrap_or(true));
        }
    }

    /// Grow `id`'s side of its parent split by `dx`/`dy` pixels.
    pub fn resize(&mut self, id: u32, dx: i32, dy: i32, area: Rect, gap: i32) {
        fn walk(n: &mut Node, id: u32, dx: i32, dy: i32, r: Rect, gap: i32) -> bool {
            let Node::Split { side_by_side, ratio, a, b } = n else { return false };
            let sbs = side_by_side.unwrap_or(r.w >= r.h);
            let in_a = contains(a, id);
            let in_b = !in_a && contains(b, id);
            if !in_a && !in_b {
                return false;
            }
            let (ra, rb) = split(r, sbs, *ratio, gap);
            let deeper = if in_a { walk(a, id, dx, dy, ra, gap) } else { walk(b, id, dx, dy, rb, gap) };
            let delta = if sbs { dx } else { dy };
            if delta != 0 && (!deeper || true) {
                let span = if sbs { r.w } else { r.h } as f32;
                let d = delta as f32 / span.max(1.0);
                *ratio = (*ratio + if in_a { d } else { -d }).clamp(MIN_RATIO, 1.0 - MIN_RATIO);
                return true;
            }
            deeper
        }
        fn contains(n: &Node, id: u32) -> bool {
            match n {
                Node::Leaf(t) => *t == id,
                Node::Split { a, b, .. } => contains(a, id) || contains(b, id),
            }
        }
        if let Some(root) = &mut self.root {
            walk(root, id, dx, dy, area, gap);
        }
    }

    pub fn swap(&mut self, x: u32, y: u32) {
        fn walk(n: &mut Node, x: u32, y: u32) {
            match n {
                Node::Leaf(t) if *t == x => *t = y,
                Node::Leaf(t) if *t == y => *t = x,
                Node::Leaf(_) => {}
                Node::Split { a, b, .. } => {
                    walk(a, x, y);
                    walk(b, x, y);
                }
            }
        }
        if let Some(root) = &mut self.root {
            walk(root, x, y);
        }
    }

    /// Tiles for `area` (already inset by gaps_out), `gap` between tiles.
    pub fn layout(&self, area: Rect, gap: i32) -> Vec<(u32, Rect)> {
        fn walk(n: &Node, r: Rect, gap: i32, out: &mut Vec<(u32, Rect)>) {
            match n {
                Node::Leaf(id) => out.push((*id, r)),
                Node::Split { side_by_side, ratio, a, b } => {
                    let sbs = side_by_side.unwrap_or(r.w >= r.h);
                    let (ra, rb) = split(r, sbs, *ratio, gap);
                    walk(a, ra, gap, out);
                    walk(b, rb, gap, out);
                }
            }
        }
        let mut out = Vec::new();
        if let Some(root) = &self.root {
            walk(root, area, gap, &mut out);
        }
        out
    }
}

fn split(r: Rect, side_by_side: bool, ratio: f32, gap: i32) -> (Rect, Rect) {
    if side_by_side {
        let aw = ((r.w - gap) as f32 * ratio).round() as i32;
        (Rect { x: r.x, y: r.y, w: aw.max(1), h: r.h }, Rect { x: r.x + aw + gap, y: r.y, w: (r.w - aw - gap).max(1), h: r.h })
    } else {
        let ah = ((r.h - gap) as f32 * ratio).round() as i32;
        (Rect { x: r.x, y: r.y, w: r.w, h: ah.max(1) }, Rect { x: r.x, y: r.y + ah + gap, w: r.w, h: (r.h - ah - gap).max(1) })
    }
}

/// Master layout: the first window on the left, the rest stacked on the right.
pub fn master(ids: &[u32], area: Rect, gap: i32, mfact: f32) -> Vec<(u32, Rect)> {
    let mut out = Vec::new();
    match ids.len() {
        0 => {}
        1 => out.push((ids[0], area)),
        n => {
            let mw = ((area.w - gap) as f32 * mfact).round() as i32;
            out.push((ids[0], Rect { x: area.x, y: area.y, w: mw, h: area.h }));
            let sx = area.x + mw + gap;
            let sw = area.right() - sx;
            let rows = (n - 1) as i32;
            let each = (area.h - gap * (rows - 1)) / rows;
            let mut y = area.y;
            for (i, id) in ids[1..].iter().enumerate() {
                let h = if i as i32 == rows - 1 { area.bottom() - y } else { each };
                out.push((*id, Rect { x: sx, y, w: sw, h }));
                y += h + gap;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect { x: 0, y: 0, w: 1600, h: 900 };

    #[test]
    fn dwindle_splits_by_aspect() {
        let mut d = Dwindle::default();
        d.insert(1, None, &[], false);
        assert_eq!(d.layout(AREA, 10), vec![(1, AREA)]);
        let r = d.layout(AREA, 10);
        d.insert(2, Some(1), &r, false);
        let r = d.layout(AREA, 10);
        assert_eq!(r[0].1, Rect { x: 0, y: 0, w: 795, h: 900 });
        assert_eq!(r[1].1, Rect { x: 805, y: 0, w: 795, h: 900 });
        d.insert(3, Some(2), &r, false);
        let r = d.layout(AREA, 10);
        // 795x900 is taller than wide: split stacked.
        assert_eq!(r[1].1.x, 805);
        assert_eq!(r[2].1.x, 805);
        assert!(r[2].1.y > r[1].1.y);
    }

    #[test]
    fn remove_collapses_parent() {
        let mut d = Dwindle::default();
        d.insert(1, None, &[], false);
        let r = d.layout(AREA, 10);
        d.insert(2, Some(1), &r, false);
        d.remove(1);
        assert_eq!(d.layout(AREA, 10), vec![(2, AREA)]);
        d.remove(2);
        assert!(d.layout(AREA, 10).is_empty());
    }

    #[test]
    fn toggle_and_resize() {
        let mut d = Dwindle::default();
        d.insert(1, None, &[], false);
        let r = d.layout(AREA, 0);
        d.insert(2, Some(1), &r, false);
        let r = d.layout(AREA, 0);
        d.toggle_split(2, &r);
        let r = d.layout(AREA, 0);
        assert_eq!(r[0].1.w, 1600);
        d.resize(1, 0, 90, AREA, 0);
        let r = d.layout(AREA, 0);
        assert_eq!(r[0].1.h, 540);
    }

    #[test]
    fn master_stacks_the_rest() {
        let r = master(&[1, 2, 3], AREA, 10, 0.5);
        assert_eq!(r[0].1.w, 795);
        assert_eq!(r[1].1.h + r[2].1.h + 10, 900);
    }
}
