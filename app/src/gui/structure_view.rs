//! Generic Phyre cluster inspector: header, schema, objects, references, arrays, fixups and a
//! hex view of the selected item's bytes.

use std::borrow::Cow;
use std::collections::HashSet;

use rune::{El, Tx, col};
use rune_kit::{Cell, CodeView, Kit, SplitPane, Table, TableColumn, TableRowNesting, TableState};
use smbedit_core::phyre::cluster::HEADER_FIELDS;
use smbedit_core::phyre::cluster::h;
use smbedit_core::phyre::objects::{Field, decode_object};
use smbedit_core::phyre::{ArrayModel, Cluster};
use smbedit_core::util::{hexdump, thousands};

use super::State;

pub const MAX_OBJECTS: usize = 1000;
const HEX_LIMIT: usize = 64 * 1024;

/// Where a node's bytes come from (resolved on selection, so nothing large is copied up front).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bytes {
    Object { list: usize, index: usize },
    Slot(usize),
    PointerArrayFixups,
    PointerFixups,
    ArrayFixups,
    Gpu,
}

#[derive(Debug, Clone)]
pub struct Node {
    pub cols: [String; 4],
    pub children: Vec<Node>,
    /// An instance list whose objects are decoded on first expansion.
    pub lazy: Option<usize>,
    pub bytes: Option<Bytes>,
}

impl Node {
    fn new(a: impl Into<String>, b: impl Into<String>, c: impl Into<String>, d: impl Into<String>) -> Node {
        Node { cols: [a.into(), b.into(), c.into(), d.into()], children: Vec::new(), lazy: None, bytes: None }
    }

    fn with(mut self, children: Vec<Node>) -> Node {
        self.children = children;
        self
    }

    fn bytes(mut self, b: Bytes) -> Node {
        self.bytes = Some(b);
        self
    }

    fn is_branch(&self) -> bool {
        !self.children.is_empty() || self.lazy.is_some()
    }
}

pub struct FlatRow {
    pub id: String,
    pub depth: u32,
    pub path: Vec<usize>,
    pub branch: bool,
    pub open: bool,
}

pub struct StructureView {
    pub roots: Vec<Node>,
    pub expanded: HashSet<String>,
    pub rows: Vec<FlatRow>,
    pub table: TableState,
    pub hex: String,
    pub split: f32,
}

fn layout_name(kind: u32) -> String {
    match kind {
        2 => "memory image".into(),
        3 => "packed".into(),
        k => format!("kind {k}"),
    }
}

fn field_node(f: &Field) -> Node {
    Node::new(f.name.clone(), f.display(), f.type_name.clone(), format!("+{:#x} / {}", f.offset, f.size))
        .with(f.children.iter().map(field_node).collect())
}

impl StructureView {
    pub fn new(c: &Cluster, model: Option<&ArrayModel>) -> StructureView {
        let ns = &c.namespace;
        let mut roots = Vec::new();

        let header: Vec<Node> =
            HEADER_FIELDS.iter().zip(c.header.iter()).map(|(name, v)| Node::new(*name, thousands(*v as u64), "u32", "")).collect();
        roots.push(Node::new("Cluster header", format!("platform {}", c.platform_name()), "", "").with(header));

        let mut classes: Vec<usize> = (0..ns.classes.len()).collect();
        classes.sort_by_key(|&i| ns.classes[i].name.to_lowercase());
        let schema = classes
            .into_iter()
            .map(|i| {
                let d = &ns.classes[i];
                let parent = d.super_class.map(|p| ns.classes[p].name.clone()).unwrap_or_else(|| "—".into());
                let members = d
                    .members
                    .iter()
                    .map(|m| Node::new(m.name.clone(), format!("flags {:#x}", m.flags), m.type_name.clone(), format!("+{:#x} / {}", m.offset, m.size)))
                    .collect();
                Node::new(d.name.clone(), format!("extends {parent}"), layout_name(d.layout_kind()), format!("size {}", d.size())).with(members)
            })
            .collect();
        roots.push(
            Node::new("Schema", format!("{} classes, {} primitive types", ns.classes.len(), ns.type_names.len()), "", "").with(schema),
        );

        let total: u64 = c.instance_lists.iter().map(|il| il.count as u64).sum();
        let lists = c
            .instance_lists
            .iter()
            .enumerate()
            .map(|(idx, il)| {
                let mut n = Node::new(
                    il.class_name.clone(),
                    format!("{} object(s)", thousands(il.count as u64)),
                    "",
                    format!("objects {} / arrays {}", thousands(il.objects_size as u64), thousands(il.arrays_size as u64)),
                );
                if il.count > 0 {
                    n.lazy = Some(idx);
                }
                n
            })
            .collect();
        roots.push(
            Node::new("Instance lists", format!("{} lists, {} objects", c.instance_lists.len(), thousands(total)), "", "").with(lists),
        );

        if !c.user_fixups.is_empty() {
            let refs = c.user_fixups.iter().map(|fx| Node::new(fx.text(), "", ns.type_name(fx.type_id), "")).collect();
            roots.push(Node::new("Named references", c.user_fixups.len().to_string(), "", "").with(refs));
        }

        match model {
            Some(m) => {
                let slots = m
                    .slots
                    .iter()
                    .enumerate()
                    .map(|(i, s)| {
                        let il = &c.instance_lists[s.list_index];
                        let preview =
                            if s.is_string() { s.text().chars().take(80).collect() } else { format!("{} bytes", thousands(s.data.len() as u64)) };
                        Node::new(
                            format!("{}[{}].{}", il.class_name, s.object_index, s.member_path),
                            preview,
                            if s.is_string() { "string".to_string() } else { s.container_type.clone() },
                            format!("@{} / {}", thousands(s.offset as u64), thousands(s.data.len() as u64)),
                        )
                        .bytes(Bytes::Slot(i))
                    })
                    .collect();
                roots.push(Node::new("Arrays", format!("{} array(s)", m.slots.len()), "", "").with(slots));
            }
            None => roots.push(Node::new("Arrays", "this file uses an encoding the editor cannot decode yet", "", "")),
        }

        let fx_total = c.array_fixups.len() + c.pointer_fixups.len() + c.pointer_array_fixups.len();
        roots.push(Node::new("Fixup tables", format!("{} bytes", thousands(fx_total as u64)), "", "").with(vec![
            Node::new("pointer-array fixups", format!("{} bytes", thousands(c.pointer_array_fixups.len() as u64)), "", "")
                .bytes(Bytes::PointerArrayFixups),
            Node::new("pointer fixups", format!("{} bytes", thousands(c.pointer_fixups.len() as u64)), "", "").bytes(Bytes::PointerFixups),
            Node::new("array fixups", format!("{} bytes", thousands(c.array_fixups.len() as u64)), "", "").bytes(Bytes::ArrayFixups),
        ]));
        roots.push(
            Node::new(
                "GPU data",
                format!("{} bytes", thousands(c.gpu_data.len() as u64)),
                "",
                format!(
                    "index {} / vertex {} / texture {}",
                    thousands(c.header[h::INDEX_BUFFER_SIZE] as u64),
                    thousands(c.header[h::VERTEX_BUFFER_SIZE] as u64),
                    thousands(c.header[h::MAX_TEXTURE_BUFFER_SIZE] as u64)
                ),
            )
            .bytes(Bytes::Gpu),
        );

        let mut v = StructureView {
            roots,
            expanded: HashSet::from(["2".to_string()]),
            rows: Vec::new(),
            table: TableState::new().key("structure"),
            hex: String::new(),
            split: 0.72,
        };
        v.flatten();
        v
    }

    pub fn node(&self, path: &[usize]) -> &Node {
        let mut n = &self.roots[path[0]];
        for &i in &path[1..] {
            n = &n.children[i];
        }
        n
    }

    fn node_mut(&mut self, path: &[usize]) -> &mut Node {
        let mut n = &mut self.roots[path[0]];
        for &i in &path[1..] {
            n = &mut n.children[i];
        }
        n
    }

    pub fn flatten(&mut self) {
        fn walk(nodes: &[Node], prefix: &str, path: &mut Vec<usize>, expanded: &HashSet<String>, out: &mut Vec<FlatRow>) {
            for (i, n) in nodes.iter().enumerate() {
                let id = if prefix.is_empty() { i.to_string() } else { format!("{prefix}/{i}") };
                path.push(i);
                let open = expanded.contains(&id);
                out.push(FlatRow { id: id.clone(), depth: (path.len() - 1) as u32, path: path.clone(), branch: n.is_branch(), open });
                if open {
                    walk(&n.children, &id, path, expanded, out);
                }
                path.pop();
            }
        }
        let mut rows = Vec::new();
        walk(&self.roots, "", &mut Vec::new(), &self.expanded, &mut rows);
        self.rows = rows;
    }

    /// Expand or collapse the node `id`, decoding an instance list's objects on first expansion.
    pub fn toggle(&mut self, id: &str, open: bool, c: &Cluster) {
        if open {
            self.expanded.insert(id.to_string());
            if let Some(path) = self.rows.iter().find(|r| r.id == id).map(|r| r.path.clone()) {
                let node = self.node_mut(&path);
                if let Some(list) = node.lazy.take() {
                    node.children = objects(c, list);
                }
            }
        } else {
            self.expanded.remove(id);
        }
        self.flatten();
    }

    pub fn select(&mut self, id: &str, c: &Cluster, model: Option<&ArrayModel>) {
        let Some(path) = self.rows.iter().find(|r| r.id == id).map(|r| r.path.clone()) else { return };
        let Some(src) = self.node(&path).bytes else { return };
        let data: &[u8] = match src {
            Bytes::Object { list, index } => {
                let il = &c.instance_lists[list];
                let start = (index * il.stride).min(il.data.len());
                &il.data[start..(start + il.stride).min(il.data.len())]
            }
            Bytes::Slot(i) => match model {
                Some(m) => &m.slots[i].data,
                None => &[],
            },
            Bytes::PointerArrayFixups => &c.pointer_array_fixups,
            Bytes::PointerFixups => &c.pointer_fixups,
            Bytes::ArrayFixups => &c.array_fixups,
            Bytes::Gpu => &c.gpu_data,
        };
        self.hex = hexdump(&data[..data.len().min(HEX_LIMIT)], 0);
        if data.len() > HEX_LIMIT {
            self.hex.push_str(&format!("\n… ({} bytes total)", thousands(data.len() as u64)));
        }
    }
}

fn objects(c: &Cluster, list: usize) -> Vec<Node> {
    let il = &c.instance_lists[list];
    let stride = il.stride;
    let mut out = Vec::new();
    for i in 0..(il.count as usize).min(MAX_OBJECTS) {
        let data = if stride > 0 { &il.data[(i * stride).min(il.data.len())..((i + 1) * stride).min(il.data.len())] } else { &[][..] };
        let fields = if stride > 0 { decode_object(&c.namespace, il.class, data, 0, 0) } else { Vec::new() };
        out.push(
            Node::new(format!("[{i}]"), "", il.class_name.clone(), format!("+{:#x} / {stride}", i * stride))
                .with(fields.iter().map(field_node).collect())
                .bytes(Bytes::Object { list, index: i }),
        );
    }
    if il.count as usize > MAX_OBJECTS {
        out.push(Node::new(format!("… {} more", thousands(il.count as u64 - MAX_OBJECTS as u64)), "", "", ""));
    }
    out
}

fn sv(s: &State) -> &StructureView {
    s.editor.as_ref().and_then(|e| e.structure.as_ref()).expect("structure view")
}

fn sv_mut(s: &mut State) -> &mut StructureView {
    s.ed().structure.as_mut().expect("structure view")
}

pub fn view(s: &State, k: &Kit) -> El {
    let v = sv(s);
    let table = Table::new(
        |s: &State| &sv(s).table,
        |s: &mut State| &mut sv_mut(s).table,
        |s: &State| sv(s).rows.len(),
        |s: &State, i| Cow::Borrowed(sv(s).rows[i].id.as_str()),
    )
    .column(TableColumn::new("item", "Item").flex(3.0).min(220.0))
    .column(TableColumn::new("value", "Value").flex(2.0).min(120.0))
    .column(TableColumn::new("type", "Type").flex(1.2).min(90.0))
    .column(TableColumn::new("where", "Offset / size").flex(1.2).min(110.0))
    .cell(|s: &State, i, col| {
        let v = sv(s);
        let n = v.node(&v.rows[i].path);
        let j = match col {
            "item" => 0,
            "value" => 1,
            "type" => 2,
            _ => 3,
        };
        let c = Cell::text(n.cols[j].clone());
        if j >= 2 { c.muted() } else { c }
    })
    .row_nesting(|s: &State, i| {
        let r = &sv(s).rows[i];
        if r.branch { TableRowNesting::branch(r.depth, r.open) } else { TableRowNesting::leaf(r.depth) }
    })
    .on_toggle(|s: &mut State, id: &str, open: bool, _tx: &mut Tx| {
        let ed = s.ed();
        if let (Some(pkg), Some(v)) = (ed.package.as_ref(), ed.structure.as_mut()) {
            v.toggle(id, open, &pkg.cluster);
        }
    })
    .on_select(|s: &mut State, id: &str, _tx: &mut Tx| {
        let ed = s.ed();
        if let (Some(pkg), Some(v)) = (ed.package.as_ref(), ed.structure.as_mut()) {
            v.select(id, &pkg.cluster, pkg.model.as_ref());
        }
    })
    .scroll_bar(true)
    .name("Structure")
    .build(s, k)
    .key("structure-table");

    let hex: El = if v.hex.is_empty() {
        col().key("structure-hex").w_full().h_full().padding(8.0).child(
            rune::text("Select an object, array, fixup table or GPU data to see its bytes.").font(k.ty.ui).color(k.c.text_muted),
        )
    } else {
        CodeView::new(&v.hex).scroll_bar(true).build(k).key("structure-hex").w_full().h_full()
    };
    SplitPane::vertical(v.split, table, hex)
        .key("structure-split")
        .min_sizes(120.0, 80.0)
        .label("Resize the hex view")
        .on_change(|s: &mut State, r| sv_mut(s).split = r)
        .build(k)
        .w_full()
        .h_full()
        .min_h(0.0)
}
