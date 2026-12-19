//! Throwaway network map. Compare Rune Kit NodeGraph and Canvas with the same fixtures.
use crate::{icons, window::Window};
use rune::{
    Color, Cursor, El, Key, KeyEvent, LineCap, Path, Shape, TextStyle, Tx, canvas_with, col, el,
    row, text,
};
use rune_kit::{
    Canvas, EdgeStyle, GraphEdge, GraphNode, Kit, NodeGraph, NodeGraphChange, NodeGraphState,
    PortEndpoint, PortSide, PortSpec, PortTone, ZoomPan,
};
use std::time::Duration;

type Point = [f32; 2];
const NAMES: [&str; 28] = [
    "Mac",
    "Studio",
    "Shaman relay",
    "Loft",
    "Field",
    "Pocket",
    "Archive",
    "Forge",
    "Maple",
    "Olive",
    "Cedar",
    "Larch",
    "Birch",
    "Ash",
    "Juniper",
    "Willow",
    "Spruce",
    "Aspen",
    "Linden",
    "Elm",
    "Beech",
    "Oak",
    "Fir",
    "Walnut",
    "Redwood",
    "Alder",
    "Pine",
    "Cypress",
];
const POS: [Point; 28] = [
    [370., 270.],
    [855., 270.],
    [590., 80.],
    [880., 75.],
    [104., 99.],
    [103., 390.],
    [246., 449.],
    [640., 450.],
    [-350., 245.],
    [738., -175.],
    [-325., 115.],
    [-270., -20.],
    [-162., -140.],
    [900., -157.],
    [-19., -197.],
    [143., -208.],
    [292., -211.],
    [1065., -107.],
    [442., -211.],
    [589., -203.],
    [-316., 386.],
    [1190., -13.],
    [-256., 534.],
    [-114., 622.],
    [61., 685.],
    [1191., 210.],
    [377., 683.],
    [603., 666.],
];
const GLYPHS: [char; 8] = [
    '\u{f109}', '\u{f108}', '\u{f0ec}', '\u{f233}', '\u{f109}', '\u{f10b}', '\u{f187}', '\u{f120}',
];

#[derive(Clone, Copy, PartialEq)]
enum Route {
    Direct,
    Relay,
    Ready,
    Quiet,
    Idle,
}
use Route::*;
impl Route {
    fn tone(self) -> PortTone {
        match self {
            Direct => PortTone::Success,
            Relay => PortTone::Warning,
            Ready => PortTone::Info,
            _ => PortTone::Neutral,
        }
    }
    fn ink(self, k: &Kit) -> Color {
        match self {
            Direct => k.c.success.fg,
            Relay => k.c.warning.fg,
            Ready => k.c.info.fg,
            _ => k.c.text_muted,
        }
    }
}

#[derive(Clone)]
struct Link {
    from: usize,
    to: usize,
    owner: usize,
    route: Route,
    bend: f32,
    label: String,
}
impl Link {
    fn new(from: usize, to: usize, owner: usize, route: Route, bend: f32, label: &str) -> Self {
        Self {
            from,
            to,
            owner,
            route,
            bend,
            label: label.into(),
        }
    }
    fn point(&self, t: f32) -> Point {
        let [x, y] = POS[self.from];
        let [u, v] = POS[self.to];
        let (a, b) = (u - x, v - y);
        let offset = self.bend * 4. * t * (1. - t) / a.hypot(b);
        [x + a * t - b * offset, y + b * t + a * offset]
    }
}

pub(crate) struct Map {
    canvas: bool,
    crowded: bool,
    partial: bool,
    step: u8,
    selected: usize,
    details: bool,
    viewport: Point,
    graph: NodeGraphState,
    zoom: ZoomPan,
    now: f64,
    due: Option<f64>,
}
fn map(w: &mut Window) -> &mut Map {
    w.map.as_deref_mut().unwrap()
}
impl Map {
    pub(crate) fn new(canvas: bool, step: u8, crowded: bool) -> Box<Self> {
        let mut m = Box::new(Self {
            canvas,
            step,
            crowded,
            partial: false,
            selected: 1,
            details: false,
            viewport: [1100., 600.],
            graph: NodeGraphState::new(),
            zoom: ZoomPan::new(),
            now: 0.,
            due: None,
        });
        m.rebuild();
        m
    }
    fn count(&self) -> usize {
        if self.crowded { 28 } else { 8 }
    }
    fn links(&self) -> Vec<Link> {
        let mut links = vec![
            Link::new(0, 2, 3, Relay, -64., "D · Relay"),
            Link::new(2, 3, 3, Relay, 0., "D"),
            Link::new(0, 1, 28, Direct, 0., "B · Direct"),
            Link::new(1, 0, 29, Idle, -52., "Idle"),
            Link::new(0, 4, 4, Direct, 0., "C · Direct"),
            Link::new(5, 0, 5, Quiet, 0., "E · Open"),
            Link::new(0, 6, 6, Idle, 0., ""),
            Link::new(
                0,
                7,
                7,
                Direct,
                0.,
                if self.step == 0 {
                    "F · Direct"
                } else {
                    "G · New TCP"
                },
            ),
        ];
        if self.step != 1 {
            links.push(Link::new(0, 1, 1, Direct, -52., "A · Direct"))
        }
        if self.step == 1 || !self.partial {
            let (route, label) = if self.step == 1 {
                (Relay, "A · Relay")
            } else {
                (Ready, "A · Backup")
            };
            links.push(Link::new(0, 2, 1, route, 0., ""));
            links.push(Link::new(2, 1, 1, route, 0., label));
        }
        for i in 8..self.count() {
            let route = match i % 4 {
                1 => Relay,
                2 => Idle,
                _ => Direct,
            };
            let from = if route == Relay { 2 } else { 0 };
            let (a, b) = if (i - 8).is_multiple_of(5) && i % 4 > 1 {
                (i, from)
            } else {
                (from, i)
            };
            links.push(Link::new(a, b, i, route, 0., ""));
            if i % 4 == 0 && i == self.selected {
                links.push(Link::new(0, 2, i, Ready, -31., ""));
                links.push(Link::new(2, i, i, Ready, 25., "Backup"));
            }
        }
        links
    }
    fn description(&self, i: usize) -> &'static str {
        match i {
            0 => "This machine",
            1 if self.step == 1 => "1 direct · 1 relay",
            1 if self.partial => "2 direct · 1 backup",
            1 => "2 direct",
            2 => "Forwarding",
            3 => "Local discovery",
            4 => "Tailscale peer · DERP",
            5 => "Access paused",
            6 => "Idle",
            7 if self.step > 0 => "F closed · G opened",
            7 => "Direct QUIC",
            _ => ["Direct · backup", "Relayed QUIC", "Idle", "Direct TCP"][i % 4],
        }
    }
    fn target(&self) -> usize {
        match self.selected {
            28 | 29 => 1,
            i => i,
        }
    }
    fn select(&mut self, i: usize) {
        self.selected = match i {
            0 => 1,
            2 if self.step == 1 => 1,
            2 => 3,
            _ => i,
        };
        self.details = true;
        if self.crowded {
            self.rebuild();
        }
    }
    fn rebuild(&mut self) {
        let mut graph = NodeGraphState::new().with_allow_cycles(true);
        let mut nodes: Vec<_> = (0..self.count())
            .map(|i| {
                let [x, y] = POS[i];
                GraphNode::new(i.to_string(), NAMES[i], [x - 68., y - 46.])
                    .size(136., 92.)
                    .subtitle(self.description(i))
            })
            .collect();
        use PortSide::*;
        for (id, l) in self.links().iter().enumerate() {
            let (a, b) = (l.from, l.to);
            let (sa, sb, off) = match (a, b) {
                (0, 1) if l.owner == 1 => (Right, Left, 0.08),
                (1, 0) => (Left, Right, 0.94),
                (0, 2) if l.owner == 3 => (Top, Left, 0.25),
                (0, 2) => (Top, Bottom, 0.78),
                (2, 1) => (Right, Top, 0.45),
                (0, 6) => (Bottom, Top, 0.20),
                (0, 7) => (Bottom, Left, 0.80),
                _ if POS[a][0] > POS[b][0] => (Left, Right, 0.5),
                _ => (Right, Left, 0.5),
            };
            let key = format!("{}-{id}", l.owner);
            let tone = l.route.tone();
            nodes[a].ports.push(
                PortSpec::output(key.clone(), "")
                    .side(sa)
                    .offset(off)
                    .tone(tone),
            );
            nodes[b].ports.push(
                PortSpec::input(key.clone(), "")
                    .side(sb)
                    .offset(off)
                    .tone(tone),
            );
            let mut edge = GraphEdge::new(
                key.clone(),
                PortEndpoint::new(a.to_string(), key.clone()),
                PortEndpoint::new(b.to_string(), key),
            )
            .tone(tone);
            if a != 0 || b != 2 || l.owner != 3 {
                edge = edge.style(EdgeStyle::Straight)
            }
            if !l.label.is_empty() {
                edge = edge.label(format!(
                    "{} {}",
                    if POS[a][0] > POS[b][0] { "←" } else { "→" },
                    l.label
                ))
            }
            graph.add_edge(edge);
        }
        for n in nodes {
            graph.add_node(n)
        }
        std::mem::swap(graph.camera_mut(), self.graph.camera_mut());
        self.graph = graph;
    }
    fn fit(&mut self, tx: &mut Tx) {
        self.graph.measure_viewport(self.viewport, 26., 0.2, 4.);
        self.graph.fit_graph(tx);
        self.zoom.fit(tx)
    }
    fn advance(&mut self, step: u8) {
        self.step = step;
        self.due = None;
        self.rebuild()
    }
    pub(crate) fn poll(&mut self, clock: f64, tx: &mut Tx) -> bool {
        self.now = clock;
        if let Some(due) = self.due {
            if clock >= due {
                self.advance(self.step + 1);
                if self.step < 2 {
                    self.due = Some(clock + 4.);
                    tx.wake_after(Duration::from_secs(4))
                }
                return true;
            }
            tx.wake_after(Duration::from_secs_f64(due - clock));
        }
        false
    }
}

fn txt(s: impl Into<String>, size: f32, weight: f32, c: Color) -> El {
    text(s.into())
        .font(TextStyle::new(size, weight))
        .color(c)
        .nowrap()
}
fn control(k: &Kit, label: &str, active: bool, f: impl Fn(&mut Map, &mut Tx) + 'static) -> El {
    row()
        .items_center()
        .justify_center()
        .px(11.)
        .h(29.)
        .radius(7.)
        .no_window_drag()
        .key(format!("map-{label}"))
        .label(label.to_owned())
        .role("button")
        .focusable(true)
        .cursor(Cursor::Pointer)
        .fill(if active { k.c.layer_03 } else { k.c.layer_01 })
        .border(
            1.,
            if active {
                k.c.border_focus
            } else {
                k.c.border_base
            },
        )
        .child(txt(
            label,
            12.,
            550.,
            if active {
                k.c.text_base
            } else {
                k.c.text_muted
            },
        ))
        .on_press(move |w: &mut Window, tx: &mut Tx| f(map(w), tx))
}
fn node_ink(k: &Kit, i: usize) -> Color {
    match i {
        0 => k.c.info.fg,
        2 | 3 => Relay.ink(k),
        5 | 6 => Idle.ink(k),
        8.. if i % 4 == 1 => Relay.ink(k),
        8.. if i % 4 == 2 => Idle.ink(k),
        _ => Direct.ink(k),
    }
}
fn nodes(m: &Map, k: &Kit) -> El {
    let target = m.target();
    // Give the built-in midpoint labels an opaque backing over the wires.
    let mut graph_kit = k.clone();
    graph_kit.c.layer_02 = k.c.bg_base;
    graph_kit.c.border_strong = k.c.text_faint;
    graph_kit.c.border_muted = k.c.text_faint.alpha(0.4);
    graph_kit.c.text_muted = k.c.text_base;
    NodeGraph::new(|w: &mut Window| &mut map(w).graph)
        .key("topology")
        .label("Network graph")
        .read_only(true)
        .min_scale(0.2)
        .padding(26.)
        .node_view(move |n, _, kit| {
            let i = n.id.as_str().parse::<usize>().unwrap();
            let c = node_ink(kit, i);
            col()
                .items_center()
                .justify_center()
                .gap(4.)
                .radius(13.)
                .fill(kit.c.layer_01)
                .border(
                    if i == target { 3. } else { 1. },
                    if i == target { c } else { c.alpha(0.65) },
                )
                .child(icons::glyph(
                    GLYPHS.get(i).copied().unwrap_or(GLYPHS[1]),
                    25.,
                    c,
                ))
                .child(txt(&n.title, 15., 600., kit.c.text_base))
                .child(txt(n.subtitle.clone().unwrap_or_default(), 12., 450., c))
        })
        .on_change(|w, change, _| {
            if let NodeGraphChange::SelectionChanged { nodes, edges } = change {
                let m = map(w);
                if let Some(i) = edges
                    .last()
                    .and_then(|e| e.as_str().split('-').next()?.parse::<usize>().ok())
                {
                    m.select(i)
                } else if let Some(i) = nodes.last().and_then(|n| n.as_str().parse::<usize>().ok())
                {
                    m.select(i)
                }
            }
        })
        .build(&m.graph, m.viewport, &graph_kit)
}

fn wire(mut s: Shape, l: &Link, color: Color, on: bool) -> Shape {
    let [a, b] = l.point(0.);
    let [u, v] = l.point(1.);
    let len = (u - a).hypot(v - b);
    let steps = (len / 4.).ceil() as usize;
    let width = if on { 3.5 } else { 2. };
    let path = Path::new().move_to([a, b]).quad_to(
        [
            2. * l.point(0.5)[0] - (a + u) / 2.,
            2. * l.point(0.5)[1] - (b + v) / 2.,
        ],
        [u, v],
    );
    if on {
        s = s.stroke_path(&path, 10., LineCap::Round, color.alpha(0.12))
    }
    if matches!(l.route, Direct | Relay) {
        s = s.stroke_path(&path, width, LineCap::Round, color)
    } else {
        let (gap, segment) = match l.route {
            Ready => (4, 2),
            Quiet => (6, 4),
            _ => (3, 1),
        };
        for j in (0..steps).step_by(gap) {
            s = s.line(
                l.point(j as f32 / steps as f32),
                l.point((j + segment).min(steps) as f32 / steps as f32),
                width,
                LineCap::Round,
                color,
            );
        }
    }
    let t = if len < 240. { 0.66 } else { 0.76 };
    let [x, y] = l.point(t);
    let [x1, y1] = l.point(t + 0.01);
    let theta = (y1 - y).atan2(x1 - x);
    let (sn, cs) = theta.sin_cos();
    s.fill_path(
        &Path::new().polygon(vec![
            [x + 7. * cs, y + 7. * sn],
            [x - 6. * cs - 5. * sn, y - 6. * sn + 5. * cs],
            [x - 6. * cs + 5. * sn, y - 6. * sn - 5. * cs],
        ]),
        color,
    )
}

fn canvas(m: &Map, k: &Kit) -> El {
    let (size, [dx, dy]) = if m.crowded {
        ([1740., 1040.], [445., 264.])
    } else {
        ([1000., 540.], [0., 0.])
    };
    let mut links = m.links();
    links.sort_by_key(|l| l.owner == m.selected);
    let lines: Vec<_> = links
        .iter()
        .map(|l| (l.clone(), l.route.ink(k), l.owner == m.selected))
        .collect();
    let grid = k.c.text_faint.alpha(0.34);
    let mut world = el()
        .size(size[0], size[1])
        .child(
            canvas_with(move |_, _| {
                let mut s = Shape::new();
                for x in (0..size[0] as i32).step_by(21) {
                    for y in (0..size[1] as i32).step_by(21) {
                        s = s.rect([x as f32, y as f32, 1.5, 1.5], grid);
                    }
                }
                s
            })
            .absolute(0., 0.)
            .size(size[0], size[1]),
        )
        .child(
            canvas_with(move |_, _| {
                let mut s = Shape::new();
                for (l, c, on) in &lines {
                    s = wire(s, l, *c, *on)
                }
                s
            })
            .absolute(dx, dy)
            .size(size[0], size[1]),
        );
    for (id, l) in links.iter().enumerate() {
        let owner = l.owner;
        let c = l.route.ink(k);
        let [x, y] = l.point(if owner == 3 && l.from == 0 { 0.46 } else { 0.5 });
        if !l.label.is_empty() {
            let width = l.label.len() as f32 * 7.5 + 20.;
            world = world.child(
                row()
                    .absolute(x + dx - width / 2., y + dy - 13.)
                    .size(width, 26.)
                    .items_center()
                    .justify_center()
                    .fill(k.c.bg_base)
                    .radius(7.)
                    .border(1., c.alpha(if owner == m.selected { 1. } else { 0.48 }))
                    .cursor(Cursor::Pointer)
                    .key(format!("link-{id}"))
                    .role("button")
                    .label(l.label.clone())
                    .focusable(true)
                    .on_press(move |w: &mut Window| map(w).select(owner))
                    .child(txt(&l.label, 13., 550., c)),
            );
        }
    }
    for (i, [x, y]) in POS.iter().copied().enumerate().take(m.count()) {
        let c = node_ink(k, i);
        let selected = m.target() == i;
        let icon = el()
            .size(64., 64.)
            .radius(if i == 2 { 15. } else { 32. })
            .fill(k.c.bg_base)
            .child(
                row()
                    .size(64., 64.)
                    .radius(if i == 2 { 15. } else { 32. })
                    .items_center()
                    .justify_center()
                    .fill(c.alpha(if selected { 0.27 } else { 0.14 }))
                    .border(if selected { 3. } else { 2. }, c)
                    .child(icons::glyph(
                        GLYPHS.get(i).copied().unwrap_or(GLYPHS[1]),
                        28.,
                        k.c.text_base,
                    )),
            );
        world = world.child(
            col()
                .absolute(x + dx - 76., y + dy - 32.)
                .size(152., 114.)
                .items_center()
                .gap(3.)
                .key(format!("machine-{i}"))
                .cursor(Cursor::Pointer)
                .label(NAMES[i])
                .role("button")
                .focusable(true)
                .on_press(move |w: &mut Window| map(w).select(i))
                .child(icon)
                .child(row().px(4.).fill(k.c.bg_base).child(txt(
                    NAMES[i],
                    16.,
                    600.,
                    k.c.text_base,
                )))
                .child(
                    row()
                        .px(3.)
                        .fill(k.c.bg_base)
                        .child(txt(m.description(i), 13., 450., c)),
                ),
        );
    }
    Canvas::new(|w: &mut Window| &mut map(w).zoom, size, world)
        .key("paths")
        .label("Network paths")
        .padding(16.)
        .min_scale(0.2)
        .max_scale(4.)
        .grows(true)
        .build(&m.zoom, m.viewport)
}

fn inspector(m: &Map, k: &Kit) -> El {
    let i = m.selected;
    let name = NAMES[m.target()];
    let incoming =
        i == 29 || i == 5 || ((8..28).contains(&i) && (i - 8).is_multiple_of(5) && i % 4 > 1);
    let direction = if incoming {
        format!("{name} → Mac")
    } else {
        format!("Mac → {name}")
    };
    let (path, backup, topic, fact) = match i {
        1 if m.step == 1 => (
            "A · Shaman relay · QUIC",
            "No backup",
            "Same connection",
            "The relay took over on A. Local leg via UDP. Far leg unknown. Trying direct again.",
        ),
        1 => (
            "A · Direct QUIC",
            "Relay backup ready",
            "Same connection",
            if m.step == 2 {
                "A returned to direct. Both ends validated the relay again."
            } else {
                "A and B are independent connections. Studio’s reverse pairing is idle."
            },
        ),
        28 => (
            "B · Direct QUIC",
            "No backup",
            "Independent connection",
            "B stays direct while A switches paths. A successful relay check alone cannot establish readiness.",
        ),
        29 => (
            "Paired · idle",
            "",
            "Reverse pairing",
            "Studio has separate access to Mac. No open connection in this direction.",
        ),
        3 => (
            "D · Shaman relay · QUIC",
            "Backup unknown",
            "Local discovery",
            "Mac saw a local announcement. Work uses the relay. Local leg via UDP. Far leg unknown.",
        ),
        4 => (
            "C · Direct QUIC",
            "Backup unknown",
            "Tailscale peer · DERP",
            "Matched peer status from 2 s ago. The exact route for this flow is unknown.",
        ),
        5 => (
            "E · Open · quiet",
            "No backup",
            "Access paused",
            "Mac paused access. The connection remains open with no session work.",
        ),
        6 => (
            "Paired · idle",
            "",
            "No open connection",
            "Mac still holds the pairing.",
        ),
        7 if m.step > 0 => (
            "G · Direct TCP",
            "No backup",
            "Reconnected",
            "F closed. A new HTTP/2 connection G restored the subscription.",
        ),
        7 => (
            "F · Direct QUIC",
            "No backup",
            "Direct",
            "The session uses F. No validated path is ready to take over.",
        ),
        _ => (
            m.description(i),
            ["Relay backup ready", "Backup unknown", "", "No backup"][i % 4],
            "Observed by Mac",
            if i % 4 == 1 {
                "Local leg via UDP. Far leg unknown."
            } else {
                "This pairing is independent of Studio."
            },
        ),
    };
    let backup = if m.partial && matches!(i, 1 | 28) {
        if m.step == 1 {
            "Backup unknown"
        } else {
            "1 backup across A and B · owner unknown"
        }
    } else {
        backup
    };
    let mut panel = col()
        .w_full()
        .fill(k.c.layer_01)
        .border_sides([0., 1., 0., 0.], k.c.border_base)
        .px(18.)
        .py(9.)
        .gap(8.)
        .child(
            row()
                .items_center()
                .gap(16.)
                .child(txt(direction, 14., 600., k.c.text_base))
                .child(txt(path, 13., 550., k.c.text_base))
                .child(txt(
                    backup,
                    13.,
                    450.,
                    if backup == "Relay backup ready" {
                        Ready.ink(k)
                    } else {
                        k.c.text_muted
                    },
                ))
                .child(el().grow(1.))
                .child(control(
                    k,
                    if m.details { "Hide details" } else { "Inspect" },
                    m.details,
                    |m, _| m.details = !m.details,
                )),
        );
    if m.details {
        let mut info = row().w_full().gap(24.).child(
            col()
                .grow(1.)
                .min_w(0.)
                .gap(3.)
                .child(txt(topic, 12., 600., k.c.text_base))
                .child(text(fact).font(k.ty.ui).color(k.c.text_muted)),
        );
        if !incoming {
            info = info.child(
                col()
                    .w(232.)
                    .gap(3.)
                    .child(txt("Offered ways", 12., 600., k.c.text_base))
                    .child(txt(
                        "Direct (TCP and QUIC) · Shaman relay",
                        12.,
                        450.,
                        k.c.text_muted,
                    )),
            )
        }
        panel = panel.child(info);
    }
    panel
}
pub(crate) fn view(m: &Map, k: &Kit) -> El {
    let switch = |m: &mut Map, _: &mut Tx| m.canvas = !m.canvas;
    let band = row()
        .w_full()
        .h(52.)
        .items_center()
        .gap(8.)
        .pl(88.)
        .pr(18.)
        .fill(k.c.layer_01)
        .window_drag()
        .child(txt("Network map", 16., 600., k.c.text_base))
        .child(txt(
            if m.crowded {
                "26 paired devices"
            } else {
                "6 paired devices"
            },
            12.,
            450.,
            k.c.text_muted,
        ))
        .child(el().grow(1.))
        .child(control(k, "Small", !m.crowded, |m, tx| {
            m.crowded = false;
            if (8..28).contains(&m.selected) {
                m.selected = 1
            }
            m.rebuild();
            m.fit(tx)
        }))
        .child(control(k, "Crowded", m.crowded, |m, tx| {
            m.crowded = true;
            m.rebuild();
            m.fit(tx)
        }))
        .child(control(k, "Missing evidence", m.partial, |m, _| {
            m.partial = !m.partial;
            m.rebuild()
        }));
    let pane = el()
        .w_full()
        .min_h(0.)
        .grow(1.)
        .key("map-area")
        .on_layout_tx(|w: &mut Window, rect, tx| {
            let m = map(w);
            m.viewport = [rect[2], rect[3]];
            m.fit(tx)
        })
        .child(if m.canvas { canvas(m, k) } else { nodes(m, k) });
    let mut legend = row().w_full().px(18.).h(42.).items_center().gap(14.);
    for (route, s) in [
        (Direct, "Direct"),
        (Relay, "Relayed"),
        (Ready, "Backup ready"),
        (Idle, "Idle"),
    ] {
        legend = legend.child(txt(format!("●  {s}"), 12., 500., route.ink(k)))
    }
    legend = legend.child(el().grow(1.)).child(txt(
        "Arrows show pairing direction",
        12.,
        450.,
        k.c.text_faint,
    ));
    for (s, n) in [("−", 0.8), ("Fit", 1.), ("+", 1.25)] {
        legend = legend.child(control(k, s, false, move |m, tx| {
            if n == 1. {
                m.fit(tx)
            } else if m.canvas {
                m.zoom.zoom_by(n, tx)
            } else {
                m.graph.camera_mut().zoom_by(n, tx)
            }
        }))
    }
    let mut controls = row()
        .w_full()
        .h(52.)
        .px(16.)
        .items_center()
        .gap(6.)
        .child(control(
            k,
            if m.due.is_some() {
                "Pause"
            } else if m.step == 1 {
                "Resume"
            } else {
                "Replay"
            },
            false,
            |m, tx| {
                if m.due.take().is_none() {
                    if m.step == 2 {
                        m.advance(0)
                    }
                    m.due = Some(m.now + 4.);
                    tx.wake_after(Duration::from_secs(4))
                }
            },
        ));
    for (step, label) in [(0, "Start"), (1, "+4 s"), (2, "+8 s")] {
        controls = controls.child(control(k, label, step == m.step, move |m, _| {
            m.advance(step)
        }))
    }
    controls = controls
        .child(el().grow(1.))
        .child(txt("Prototype", 12., 450., k.c.text_muted))
        .child(control(k, "A · NodeGraph", !m.canvas, |m, _| {
            m.canvas = false
        }))
        .child(control(k, "B · Canvas", m.canvas, |m, _| m.canvas = true));
    col()
        .key("window")
        .w_full()
        .h_full()
        .fill(k.c.bg_base)
        .on_key_preview(move |w: &mut Window, ev: &KeyEvent, tx: &mut Tx| {
            if matches!(ev.key, Key::Left | Key::Right) {
                switch(map(w), tx);
                true
            } else {
                false
            }
        })
        .child(band)
        .child(pane)
        .child(legend)
        .child(inspector(m, k))
        .child(controls)
}
