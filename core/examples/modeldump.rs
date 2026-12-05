//! Research tool: dump schema + objects of a model cluster.
//! cargo run -p smbedit-core --example modeldump -- <file> [schema|objects|lists|fixups|gpu]
use smbedit_core::phyre::Cluster;
use smbedit_core::phyre::objects::{Field, decode_object};

fn print_fields(fields: &[Field], indent: usize) {
    for f in fields {
        println!("{:indent$}{:#06x} {} : {} ({}) = {}", "", f.offset, f.name, f.type_name, f.size, f.display(), indent = indent);
        print_fields(&f.children, indent + 2);
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(" ")
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args[1] == "survey" {
        use smbedit_core::phyre::fixups::{Fixups as PointerMap, Target};
        use std::collections::BTreeMap;
        let mut stats: BTreeMap<String, usize> = BTreeMap::new();
        for f in &args[2..] {
            let c = Cluster::load(f).unwrap();
            let Ok(pm) = PointerMap::parse(&c) else { continue };
            for (li, l) in c.instance_lists.iter().enumerate() {
                let u32a = |o: usize, off: usize| u32::from_le_bytes(l.object_bytes(o)[off..off + 4].try_into().unwrap());
                match l.class_name.as_str() {
                    "PVertexStream" => {
                        for o in 0..l.count as usize {
                            let b = l.object_bytes(o);
                            let name = match pm.pointer(li, o, 4) { Some(Target::User(u)) => c.user_fixups[*u].text(), _ => "?".into() };
                            *stats.entry(format!("stream {name} type={} set={}", b[5], b[6])).or_default() += 1;
                        }
                    }
                    "PMeshSegment" => {
                        for o in 0..l.count as usize {
                            let b = l.object_bytes(o);
                            *stats.entry(format!("segment prim={} idxtype={} matrixIndex={}", u32a(o, 0xd), b[0x16 + 0xc], u32a(o,4) as i32 >= 0)).or_default() += 1;
                        }
                    }
                    "PDataBlock" => {
                        for o in 0..l.count as usize {
                            *stats.entry(format!("datablock streams={} stride={}", u32a(o, 8), u32a(o, 0))).or_default() += 1;
                        }
                    }
                    _ => {}
                }
            }
            *stats.entry(format!("header tex={} gpu==idx+vtx {}", c.header[19] > 0, c.gpu_data.len() == (c.header[17] + c.header[18]) as usize)).or_default() += 1;
        }
        for (k, v) in stats { println!("{v:6} {k}"); }
        return;
    }
    if args[1] == "check" {
        for f in &args[2..] {
            let c = Cluster::load(f).unwrap();
            if c.pointer_fixups.is_empty() { continue; }
            match smbedit_core::phyre::fixups::Fixups::parse(&c) {
                Ok(m) => println!("OK {} {} {}", m.pointers.len(), m.arrays.len(), f),
                Err(e) => println!("ERR {e} | {f}"),
            }
        }
        return;
    }
    let c = Cluster::load(&args[1]).unwrap();
    let mode = args.get(2).map(String::as_str).unwrap_or("objects");
    let filter = args.get(3).cloned();
    let ns = &c.namespace;
    match mode {
        "schema" => {
            for (i, cl) in ns.classes.iter().enumerate() {
                if let Some(f) = &filter {
                    if !cl.name.contains(f.as_str()) {
                        continue;
                    }
                }
                let sup = cl.super_class.map(|s| ns.classes[s].name.clone()).unwrap_or_default();
                println!("[{i}] {} : {} size={} kind={} flags={:#x}", cl.name, sup, cl.size(), cl.layout_kind(), cl.flags);
                for m in &cl.members {
                    println!("    {:#06x} {:<32} {:<28} size={} flags={:#x} fixed={}", m.offset, m.name, m.type_name, m.size, m.flags, m.fixed_array_size);
                }
            }
        }
        "lists" => {
            for (i, l) in c.instance_lists.iter().enumerate() {
                println!(
                    "list {i}: {} id={} count={} size={} objs={} arrays={} pia={} af={} pf={} paf={}",
                    l.class_name, l.class_id, l.count, l.size, l.objects_size, l.arrays_size, l.pointers_in_arrays_count, l.array_fixup_count, l.pointer_fixup_count, l.pointer_array_fixup_count
                );
            }
            println!("header {:?}", c.header);
            println!("user fixups:");
            for (i, u) in c.user_fixups.iter().enumerate() {
                println!("  {i}: type={} {:?}", u.type_id, u.text());
            }
        }
        "objects" => {
            for (i, l) in c.instance_lists.iter().enumerate() {
                if let Some(f) = &filter {
                    if !l.class_name.contains(f.as_str()) {
                        continue;
                    }
                }
                println!("=== list {i}: {} x{} stride {}", l.class_name, l.count, l.stride);
                for o in 0..(l.count as usize).min(8) {
                    let b = l.object_bytes(o);
                    println!("-- #{o}: {}", hex(b));
                    print_fields(&decode_object(ns, l.class, b, 0, 0), 2);
                }
                println!("arrays: {}", hex(&l.arrays()[..l.arrays().len().min(512)]));
            }
        }
        "fixups" => {
            println!("pointer_array_fixups ({}): {}", c.pointer_array_fixups.len(), hex(&c.pointer_array_fixups));
            println!("pointer_fixups ({}): {}", c.pointer_fixups.len(), hex(&c.pointer_fixups));
            println!("array_fixups ({}): {}", c.array_fixups.len(), hex(&c.array_fixups));
        }
        "gpu" => {
            let n: usize = filter.and_then(|s| s.parse().ok()).unwrap_or(256);
            println!("gpu {} bytes", c.gpu_data.len());
            for (i, ch) in c.gpu_data[..n.min(c.gpu_data.len())].chunks(32).enumerate() {
                println!("{:06x}: {}", i * 32, hex(ch));
            }
        }
        "pointers" => match smbedit_core::phyre::fixups::Fixups::parse(&c) {
            Ok(m) => {
                for p in &m.pointers {
                    let tgt = match p.target {
                        smbedit_core::phyre::fixups::Target::User(i) => format!("user {i} {:?}", c.user_fixups[i].text()),
                        smbedit_core::phyre::fixups::Target::Object { list, index, offset, count } => format!(
                            "{}[{index}] +{offset} x{count}",
                            c.instance_lists.get(list).map(|l| l.class_name.as_str()).unwrap_or("?")
                        ),
                    };
                    println!("{}[{}] @{:#x} hdr {:#x} -> {tgt}", c.instance_lists[p.list].class_name, p.object, p.member_offset, p.header);
                }
            }
            Err(e) => println!("ERR {e}"),
        },
        "params" => {
            let fx = smbedit_core::phyre::fixups::Fixups::parse(&c).unwrap();
            for (li, l) in c.instance_lists.iter().enumerate() {
                if l.class_name != "PShaderParameterDefinition" { continue; }
                for o in 0..l.count as usize {
                    let b = l.object_bytes(o);
                    let name = fx.array(li, o, 4).map(|a| { let s = &l.arrays()[a.offset..]; String::from_utf8_lossy(&s[..s.iter().position(|&x| x == 0).unwrap_or(0)]).into_owned() }).unwrap_or_default();
                    println!("def {o}: {name:<28} ptype={} dtype={} off={} size={} cb={}", b[2], b[3], u16::from_le_bytes([b[5], b[6]]), u16::from_le_bytes([b[7], b[8]]), i32::from_le_bytes(b[9..13].try_into().unwrap()));
                }
            }
        }
        "imports" => {
            let fx = smbedit_core::phyre::fixups::Fixups::parse(&c).unwrap();
            for (li, l) in c.instance_lists.iter().enumerate() {
                if l.class_name != "PAssetReferenceImport" { continue; }
                for o in 0..l.count as usize {
                    let name = fx.array(li, o, 1).map(|a| { let s = &l.arrays()[a.offset..]; String::from_utf8_lossy(&s[..s.iter().position(|&x| x == 0).unwrap_or(0)]).into_owned() }).unwrap_or_default();
                    let ty = match fx.pointer(li, o, 0) { Some(smbedit_core::phyre::fixups::Target::User(u)) => c.user_fixups[*u].text(), _ => "?".into() };
                    println!("import {o}: {ty} {name}");
                }
            }
        }
        "check" => {
            for f in &args[1..] {
                if !f.ends_with(".mt") { continue; }
                let c = Cluster::load(f).unwrap();
                if c.pointer_fixups.is_empty() { continue; }
                match smbedit_core::phyre::fixups::Fixups::parse(&c) {
                    Ok(m) => println!("OK {} {} {}", m.pointers.len(), m.arrays.len(), f),
                    Err(e) => println!("ERR {e} {f}"),
                }
            }
        }
        _ => {}
    }
}

#[allow(dead_code)]
fn _unused() {}
