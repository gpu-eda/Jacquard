// SPDX-License-Identifier: Apache-2.0
//! Compiles a program's chunks to machine code with Cranelift.

use super::plan::{Chunk, Program, NONE};
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::ir::{condcodes::IntCC, types, AbiParam, InstBuilder, MemFlags, Value};
use cranelift_codegen::isa::{OwnedTargetIsa, TargetIsa};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_codegen::Context;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{Linkage, Module};
use rayon::prelude::*;
use std::collections::HashMap;

/// Runs one chunk. The arguments are the state slots, the flops' next values and
/// the wake flags.
pub type ChunkFn = unsafe extern "C" fn(*mut u64, *mut u64, *mut u8);

/// The compiled chunks. The code is freed when this is dropped.
pub struct Code {
    functions: Vec<ChunkFn>,
    module: Option<JITModule>,
}

// SAFETY: only `Drop` uses the module after `compile`. Its memory provider, the default
// one, owns pages of memory that belong to no thread.
unsafe impl Send for Code {}

impl Code {
    /// One function for each of the program's chunks, in order.
    pub fn functions(&self) -> &[ChunkFn] {
        &self.functions
    }
}

impl Drop for Code {
    fn drop(&mut self) {
        if let Some(module) = self.module.take() {
            // SAFETY: `functions` hold the only pointers into this memory. They are
            // private to `self`, and `functions()` lends them for its lifetime only.
            unsafe { module.free_memory() }
        }
    }
}

struct Emitter<'a, 'f> {
    b: FunctionBuilder<'f>,
    program: &'a Program,
    chunk: u32,
    state: Value,
    /// Values of the pins computed or loaded so far.
    values: HashMap<usize, Value>,
    /// Those with their X lanes swapped.
    swaps: HashMap<usize, Value>,
    /// Spike: how many gates are done, when each pin was last used, which are stored, and
    /// after how many gates to load a pin again.
    now: usize,
    used: HashMap<usize, usize>,
    stored: std::collections::HashSet<usize>,
    window: usize,
}

impl Emitter<'_, '_> {
    const FLAGS: MemFlags = MemFlags::trusted();

    fn pin(&mut self, pin: usize) -> Value {
        let last = self.used.insert(pin, self.now).unwrap_or(self.now);
        if let Some(&value) = self.values.get(&pin) {
            let in_state = self.program.chunk_of[pin] != self.chunk || self.stored.contains(&pin);
            if !in_state || self.now - last <= self.window {
                return value;
            }
            self.swaps.remove(&pin);
        }
        let slot = self.program.slot_of[pin];
        assert!(
            slot != NONE
                && (self.program.chunk_of[pin] != self.chunk || self.stored.contains(&pin)),
            "aigpin {pin} is used, but nothing before it computes it"
        );
        let value = self
            .b
            .ins()
            .load(types::I64, Self::FLAGS, self.state, offset(slot));
        self.values.insert(pin, value);
        value
    }

    fn x_capable(&self, pin: usize) -> bool {
        self.program.x_capable.get(pin).copied().unwrap_or(false)
    }

    fn operand(&mut self, iv: usize) -> Value {
        if iv & 1 == 0 {
            return self.pin(iv >> 1);
        }
        let lanes = self.swapped(iv >> 1);
        self.b.ins().bnot(lanes)
    }

    /// The pin with its X lanes swapped, which is its inverse once every bit is
    /// inverted too. See [`super::lanes`].
    fn swapped(&mut self, pin: usize) -> Value {
        let value = self.pin(pin);
        if !self.x_capable(pin) {
            return value;
        }
        if let Some(&swapped) = self.swaps.get(&pin) {
            return swapped;
        }
        let swapped = self.b.ins().bswap(value);
        self.swaps.insert(pin, swapped);
        swapped
    }

    fn gate(&mut self, a: usize, b: usize) -> Value {
        match (a & 1, b & 1) {
            (0, 0) => {
                let (x, y) = (self.pin(a >> 1), self.pin(b >> 1));
                self.b.ins().band(x, y)
            }
            (0, _) => {
                let (x, y) = (self.pin(a >> 1), self.swapped(b >> 1));
                self.b.ins().band_not(x, y)
            }
            (_, 0) => self.gate(b, a),
            _ => {
                let (x, y) = (self.swapped(a >> 1), self.swapped(b >> 1));
                let either = self.b.ins().bor(x, y);
                self.b.ins().bnot(either)
            }
        }
    }

    /// `value` while `en_iv` is high, the pin `q` while it's low, and X while it's X.
    fn hold(&mut self, value: Value, en_iv: usize, q: usize) -> Value {
        let (en, old) = (self.operand(en_iv), self.pin(q));
        let off = self.operand(en_iv ^ 1);
        let taken = self.b.ins().band(value, en);
        let kept = self.b.ins().band(old, off);
        let held = self.b.ins().bor(taken, kept);
        if !self.x_capable(en_iv >> 1) || !self.x_capable(q) {
            return held;
        }
        // Only an X enable is high and low at once, in the lane "can be 1". Then the
        // result can be 1 too, and already isn't surely 1.
        let unsure = self.b.ins().band(en, off);
        self.b.ins().bor(held, unsure)
    }
}

/// Byte offset of a 64-bit slot.
fn offset(slot: u32) -> i32 {
    i32::try_from(slot as u64 * 8).expect("the state is under 2 GiB")
}

fn emit(program: &Program, index: usize, ctx: &mut Context, scratch: &mut FunctionBuilderContext) {
    let chunk: &Chunk = &program.chunks[index];
    let mut b = FunctionBuilder::new(&mut ctx.func, scratch);
    let entry = b.create_block();
    b.append_block_params_for_function_params(entry);
    b.switch_to_block(entry);
    let params = b.block_params(entry);
    let (state, next, wake) = (params[0], params[1], params[2]);
    let mut e = Emitter {
        b,
        program,
        chunk: index as u32,
        state,
        values: HashMap::new(),
        swaps: HashMap::new(),
        now: 0,
        used: HashMap::new(),
        stored: Default::default(),
        window: std::env::var("JQ_WIN").map_or(usize::MAX, |v| v.parse().unwrap()),
    };
    let early = spike("JQ_EARLY");
    let flags = Emitter::FLAGS;
    let (always, branchless) = (spike("JQ_ALWAYS"), spike("JQ_NOBRANCH"));
    // Spike: what to store after which gate.
    let at: HashMap<usize, usize> = chunk
        .gates
        .iter()
        .enumerate()
        .map(|(i, g)| (g.0, i))
        .collect();
    let end = chunk.gates.len();
    let ready = |iv: usize| at.get(&(iv >> 1)).copied().unwrap_or(0);
    let mut next_at: Vec<Vec<usize>> = vec![vec![]; end + 1];
    for (n, v) in chunk.next.iter().enumerate() {
        let mut when = ready(v.d_iv);
        if let Some((en_iv, q)) = v.hold {
            when = when.max(ready(en_iv)).max(ready(q << 1));
        }
        next_at[if early && end > 0 { when } else { end }].push(n);
    }
    let mut store_at: Vec<Vec<(usize, usize)>> = vec![vec![]; end + 1];
    for (g, group) in chunk.stores.iter().enumerate() {
        for &pin in &group.pins {
            store_at[if early { at[&pin] } else { end }].push((g, pin));
        }
    }
    let mut left: Vec<usize> = chunk.stores.iter().map(|g| g.pins.len()).collect();
    let mut changed: Vec<Option<Value>> = vec![None; chunk.stores.len()];
    for i in 0..=end {
        if let Some(&(pin, x, y)) = chunk.gates.get(i) {
            let value = e.gate(x, y);
            e.values.insert(pin, value);
            e.used.insert(pin, i);
        }
        e.now = i;
        for &n in &next_at[i] {
            let v = &chunk.next[n];
            let mut value = e.operand(v.d_iv);
            if let Some((en_iv, q)) = v.hold {
                value = e.hold(value, en_iv, q);
            }
            e.b.ins().store(flags, value, next, offset(v.flop));
        }
        for &(g, pin) in &store_at[i] {
            let group = &chunk.stores[g];
            let (value, at) = (e.values[&pin], offset(program.slot_of[pin]));
            if !group.wakes.is_empty() && !always {
                let old = e.b.ins().load(types::I64, flags, state, at);
                let diff = e.b.ins().bxor(old, value);
                changed[g] = Some(match changed[g] {
                    Some(so_far) => e.b.ins().bor(so_far, diff),
                    None => diff,
                });
            }
            e.b.ins().store(flags, value, state, at);
            e.stored.insert(pin);
            left[g] -= 1;
            if left[g] > 0 {
                continue;
            }
            let Some(changed) = changed[g] else { continue };
            let any = e.b.ins().icmp_imm(IntCC::NotEqual, changed, 0);
            if branchless || early {
                for &user in &group.wakes {
                    let at = i32::try_from(user).expect("under 2^31 wake flags");
                    let old = e.b.ins().load(types::I8, flags, wake, at);
                    let new = e.b.ins().bor(old, any);
                    e.b.ins().store(flags, new, wake, at);
                }
                continue;
            }
            let (hit, done) = (e.b.create_block(), e.b.create_block());
            e.b.ins().brif(any, hit, &[], done, &[]);
            e.b.switch_to_block(hit);
            let one = e.b.ins().iconst(types::I8, 1);
            for &user in &group.wakes {
                let at = i32::try_from(user).expect("under 2^31 wake flags");
                e.b.ins().store(flags, one, wake, at);
            }
            e.b.ins().jump(done, &[]);
            e.b.switch_to_block(done);
        }
    }
    e.b.ins().return_(&[]);
    e.b.seal_all_blocks();
    e.b.finalize();
}

static COUNTS: [std::sync::atomic::AtomicUsize; 4] =
    [const { std::sync::atomic::AtomicUsize::new(0) }; 4];

/// Spike: whether an experiment is on.
pub fn spike(name: &str) -> bool {
    std::env::var_os(name).is_some()
}

fn host_isa() -> OwnedTargetIsa {
    let mut flags = settings::builder();
    // Straight-line code gains nothing from the optimiser: the spike's chunks ran
    // faster without it.
    let opt = if spike("JQ_OPT") { "speed" } else { "none" };
    for (name, value) in [("opt_level", opt), ("enable_verifier", "false")] {
        flags.set(name, value).expect("a known Cranelift setting");
    }
    cranelift_native::builder()
        .expect("Cranelift supports this CPU")
        .finish(settings::Flags::new(flags))
        .expect("the host's settings are valid")
}

/// Compile every chunk, on all of rayon's threads.
pub fn compile(program: &Program) -> Code {
    let mut module = JITModule::new(JITBuilder::with_isa(
        host_isa(),
        cranelift_module::default_libcall_names(),
    ));
    let mut signature = module.make_signature();
    let pointer = module.target_config().pointer_type();
    signature.params = vec![AbiParam::new(pointer); 3];

    let isa: &dyn TargetIsa = module.isa();
    let compiled: Vec<(u64, Vec<u8>)> = (0..program.chunks.len())
        .into_par_iter()
        .map_init(
            || (Context::new(), FunctionBuilderContext::new()),
            |(ctx, scratch), index| {
                ctx.clear();
                ctx.set_disasm(spike("JQ_COUNT"));
                ctx.func.signature = signature.clone();
                emit(program, index, ctx, scratch);
                let code = ctx
                    .compile(isa, &mut ControlPlane::default())
                    .unwrap_or_else(|e| panic!("cannot compile chunk {index}: {:?}", e.inner));
                assert!(
                    code.buffer.relocs().is_empty(),
                    "chunks refer to nothing outside themselves"
                );
                if let Some(asm) = &code.vcode {
                    use std::sync::atomic::Ordering::Relaxed;
                    for line in asm.lines().filter(|l| l.starts_with("  ")) {
                        COUNTS[0].fetch_add(1, Relaxed);
                        let stack =
                            line.contains("rsp") || line.contains("[sp") || line.contains("rbp");
                        let memory = stack || line.contains("(%") || line.contains('[');
                        COUNTS[1].fetch_add(stack as usize, Relaxed);
                        COUNTS[2].fetch_add(memory as usize, Relaxed);
                    }
                    COUNTS[3].fetch_add(code.code_buffer().len(), Relaxed);
                }
                (code.buffer.alignment as u64, code.code_buffer().to_vec())
            },
        )
        .collect();

    if spike("JQ_COUNT") {
        let [all, stack, memory, bytes] =
            [0, 1, 2, 3].map(|i| COUNTS[i].swap(0, std::sync::atomic::Ordering::Relaxed));
        eprintln!(
            "COUNT chunks={} instructions={all} stack={stack} memory={memory} bytes={bytes}",
            program.chunks.len()
        );
    }
    let ids: Vec<_> = compiled
        .iter()
        .enumerate()
        .map(|(index, (alignment, bytes))| {
            let id = module
                .declare_function(&format!("chunk_{index}"), Linkage::Local, &signature)
                .expect("chunk names are distinct");
            module
                .define_function_bytes(id, *alignment, bytes, &[])
                .expect("memory for the generated code");
            id
        })
        .collect();
    module
        .finalize_definitions()
        .expect("the generated code can be made executable");
    let functions = ids
        .into_iter()
        .map(|id| {
            let code = module.get_finalized_function(id);
            // SAFETY: the function was built with `ChunkFn`'s signature, in the
            // host's default calling convention.
            unsafe { std::mem::transmute::<*const u8, ChunkFn>(code) }
        })
        .collect();
    Code {
        functions,
        module: Some(module),
    }
}
