//! Compile a generated model's chunks with Cranelift, one object per input file.
//! usage: aigjit <dir with model_*.inc> <out dir> <none|speed> <threads>
use cranelift_codegen::{
    ir::{condcodes::IntCC, types::*, AbiParam, InstBuilder, MemFlagsData, Value},
    settings::{self, Configurable},
    Context,
};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{Linkage, Module};
use cranelift_object::{ObjectBuilder, ObjectModule};
use std::{
    collections::HashMap,
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
    time::Instant,
};

fn nums(s: &str) -> Vec<i32> {
    s.split(|c: char| !c.is_ascii_digit())
        .filter(|t| !t.is_empty())
        .map(|t| t.parse().unwrap())
        .collect()
}

fn compile(src: &str, out: &Path, opt: &str) {
    let mut flags = settings::builder();
    flags.set("opt_level", opt).unwrap();
    flags.set("is_pic", "true").unwrap();
    flags.set("enable_verifier", "false").unwrap();
    let isa = cranelift_native::builder()
        .unwrap()
        .finish(settings::Flags::new(flags))
        .unwrap();
    let mut m = ObjectModule::new(
        ObjectBuilder::new(isa, "m", cranelift_module::default_libcall_names()).unwrap(),
    );
    let (mut ctx, mut fctx) = (Context::new(), FunctionBuilderContext::new());
    let mf = MemFlagsData::trusted();
    for func in src.split("CHUNK(").skip(1) {
        let id = &func[..func.find(')').unwrap()];
        ctx.clear();
        for _ in 0..3 {
            ctx.func.signature.params.push(AbiParam::new(I64));
        }
        ctx.func.signature.call_conv = m.isa().default_call_conv();
        let mut b = FunctionBuilder::new(&mut ctx.func, &mut fctx);
        let entry = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        let (s, n, wake) = (
            b.block_params(entry)[0],
            b.block_params(entry)[1],
            b.block_params(entry)[2],
        );
        let mut v: HashMap<i32, Value> = HashMap::new();
        let mut acc: Option<Value> = None;
        // An operand is POS(n12) or NOT(n12).
        for line in func.lines().skip(1).map(str::trim) {
            let Some(p) = line.find('(') else { continue };
            let (op, k) = (&line[..p], nums(line));
            let inv: Vec<bool> = line
                .match_indices("(n")
                .map(|(i, _)| line[..i].ends_with("NOT"))
                .collect();
            match op {
                "LOAD" => {
                    let x = b.ins().load(I64, mf, s, k[1] * 8);
                    v.insert(k[0], x);
                }
                "GATE" => {
                    let (x, y) = (v[&k[1]], v[&k[2]]);
                    let r = match (inv[1], inv[2]) {
                        (false, false) => b.ins().band(x, y),
                        (false, true) => b.ins().band_not(x, y),
                        (true, false) => b.ins().band_not(y, x),
                        (true, true) => {
                            let o = b.ins().bor(x, y);
                            b.ins().bnot(o)
                        }
                    };
                    v.insert(k[0], r);
                }
                "STORE" => {
                    let x = v[&k[0]];
                    let old = b.ins().load(I64, mf, s, k[1] * 8);
                    let d = b.ins().bxor(old, x);
                    acc = Some(match acc {
                        Some(a) => b.ins().bor(a, d),
                        None => d,
                    });
                    b.ins().store(mf, x, s, k[1] * 8);
                }
                "END" => {
                    let a = acc.take().unwrap();
                    if k.is_empty() {
                        continue;
                    }
                    let (hit, next) = (b.create_block(), b.create_block());
                    let c = b.ins().icmp_imm_s(IntCC::NotEqual, a, 0);
                    b.ins().brif(c, hit, &[], next, &[]);
                    b.switch_to_block(hit);
                    let one = b.ins().iconst(I8, 1);
                    for w in k {
                        b.ins().store(mf, one, wake, w);
                    }
                    b.ins().jump(next, &[]);
                    b.switch_to_block(next);
                }
                "NEXT" | "FLOP" => {
                    let mut a: Vec<Value> = k[1..].iter().map(|x| v[x]).collect();
                    for (x, i) in a.iter_mut().zip(&inv) {
                        if *i {
                            *x = b.ins().bnot(*x);
                        }
                    }
                    let r = if op == "NEXT" {
                        a[0]
                    } else {
                        let (t, u) = (b.ins().band(a[0], a[1]), b.ins().band_not(a[2], a[1]));
                        b.ins().bor(t, u)
                    };
                    b.ins().store(mf, r, n, k[0] * 8);
                }
                "XINS" | "BEGIN" => {}
                _ => panic!("{line}"),
            }
        }
        b.ins().return_(&[]);
        b.seal_all_blocks();
        b.finalize(m.isa().frontend_config());
        let f = m
            .declare_function(&format!("chunk_{id}"), Linkage::Export, &ctx.func.signature)
            .unwrap();
        m.define_function(f, &mut ctx).unwrap();
    }
    std::fs::write(out, m.finish().emit().unwrap()).unwrap();
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mut files: Vec<_> = std::fs::read_dir(&a[1])
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("model_")
        })
        .collect();
    files.sort();
    let (t, next) = (Instant::now(), AtomicUsize::new(0));
    std::thread::scope(|s| {
        for _ in 0..a[4].parse().unwrap() {
            s.spawn(|| {
                while let Some(f) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let src = std::fs::read_to_string(f).unwrap();
                    compile(
                        &src,
                        &Path::new(&a[2])
                            .join(f.file_name().unwrap())
                            .with_extension("o"),
                        &a[3],
                    );
                }
            });
        }
    });
    println!(
        "cranelift {}: {:.2} s on {} threads",
        a[3],
        t.elapsed().as_secs_f64(),
        a[4]
    );
}
