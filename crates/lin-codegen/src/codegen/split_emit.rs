//! Object emission for a large optimised module on several threads (COMPILER.md § Parallel object
//! emission). The functions are cut into contiguous runs in module order, one object each, so linking
//! the objects in order places the code as one object would. Each thread reads the module from bitcode
//! into its own context, keeps the bodies of its run and emits.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use llvm_sys::core::*;
use llvm_sys::prelude::*;
use llvm_sys::{LLVMLinkage, LLVMVisibility};

use super::Codegen;

/// The most objects a module is cut into, and so the most threads and copies of the module.
const MAX_PARTS: usize = 6;

/// Instructions that make a further part worth reading the whole module again for.
const PART_INSTRUCTIONS: usize = 1_500;

const THREAD_STACK_BYTES: usize = 256 << 20;

fn functions(module: LLVMModuleRef) -> impl Iterator<Item = LLVMValueRef> {
    let first = unsafe { LLVMGetFirstFunction(module) };
    std::iter::successors((!first.is_null()).then_some(first), |&f| {
        let next = unsafe { LLVMGetNextFunction(f) };
        (!next.is_null()).then_some(next)
    })
}

fn globals(module: LLVMModuleRef) -> impl Iterator<Item = LLVMValueRef> {
    let first = unsafe { LLVMGetFirstGlobal(module) };
    std::iter::successors((!first.is_null()).then_some(first), |&g| {
        let next = unsafe { LLVMGetNextGlobal(g) };
        (!next.is_null()).then_some(next)
    })
}

fn blocks(function: LLVMValueRef) -> impl Iterator<Item = LLVMBasicBlockRef> {
    let first = unsafe { LLVMGetFirstBasicBlock(function) };
    std::iter::successors((!first.is_null()).then_some(first), |&b| {
        let next = unsafe { LLVMGetNextBasicBlock(b) };
        (!next.is_null()).then_some(next)
    })
}

fn instructions(block: LLVMBasicBlockRef) -> impl Iterator<Item = LLVMValueRef> {
    let first = unsafe { LLVMGetFirstInstruction(block) };
    std::iter::successors((!first.is_null()).then_some(first), |&i| {
        let next = unsafe { LLVMGetNextInstruction(i) };
        (!next.is_null()).then_some(next)
    })
}

fn is_definition(value: LLVMValueRef) -> bool {
    unsafe { LLVMIsDeclaration(value) == 0 }
}

/// The defined functions of `module` with their instruction counts, in module order.
fn defined_functions(module: LLVMModuleRef) -> Vec<(LLVMValueRef, usize)> {
    functions(module)
        .filter(|&f| is_definition(f))
        .map(|f| (f, blocks(f).map(|b| instructions(b).count()).sum()))
        .collect()
}

/// Cut `sizes` into at most `parts` contiguous runs of about equal weight, giving each item's run.
fn assign(sizes: &[usize], parts: usize) -> Vec<usize> {
    let total: usize = sizes.iter().sum::<usize>().max(1);
    let mut before = 0;
    sizes
        .iter()
        .map(|&size| {
            let part = (before + size / 2) * parts / total;
            before += size;
            part.min(parts - 1)
        })
        .collect()
}

/// Make every local symbol visible to the other parts and to nothing outside the linked binary.
fn share_local_symbols(module: LLVMModuleRef) {
    let locals = functions(module).chain(globals(module)).filter(|&v| {
        matches!(
            unsafe { LLVMGetLinkage(v) },
            LLVMLinkage::LLVMInternalLinkage | LLVMLinkage::LLVMPrivateLinkage
        )
    });
    for value in locals.collect::<Vec<_>>() {
        unsafe {
            let mut len = 0;
            let name = LLVMGetValueName2(value, &mut len);
            let mut name = std::slice::from_raw_parts(name.cast::<u8>(), len).to_vec();
            // No C or runtime symbol has a `.`, so a foreign library cannot define one of these.
            name.extend_from_slice(b".lin_local");
            LLVMSetValueName2(value, name.as_ptr().cast(), name.len());
            LLVMSetLinkage(value, LLVMLinkage::LLVMExternalLinkage);
            LLVMSetVisibility(value, LLVMVisibility::LLVMHiddenVisibility);
        }
    }
}

/// Give each global the alignment it will be emitted with. Code that reads a global another part
/// defines can then rely on it, as it does when the module is whole.
fn state_alignments(module: LLVMModuleRef) {
    unsafe {
        let layout = llvm_sys::target::LLVMGetModuleDataLayout(module);
        for global in globals(module).filter(|&g| is_definition(g)) {
            if LLVMGetAlignment(global) == 0 {
                LLVMSetAlignment(global, llvm_sys::target::LLVMPreferredAlignmentOfGlobal(layout, global));
            }
        }
    }
}

/// Turn a function into a declaration of itself, keeping its attributes.
fn remove_body(function: LLVMValueRef) {
    unsafe {
        for block in blocks(function) {
            let mut next = LLVMGetFirstInstruction(block);
            while !next.is_null() {
                let instruction = next;
                next = LLVMGetNextInstruction(instruction);
                if !LLVMGetFirstUse(instruction).is_null() {
                    LLVMReplaceAllUsesWith(instruction, LLVMGetUndef(LLVMTypeOf(instruction)));
                }
                LLVMInstructionEraseFromParent(instruction);
            }
        }
        while let Some(block) = blocks(function).next() {
            LLVMDeleteBasicBlock(block);
        }
        if LLVMHasPersonalityFn(function) != 0 {
            LLVMSetPersonalityFn(function, std::ptr::null_mut());
        }
        LLVMSetLinkage(function, LLVMLinkage::LLVMExternalLinkage);
    }
}

/// Reduce a copy of the module to what part `part` defines. Data is defined by part 0; the others
/// keep its contents to read, as `available_externally`, so that they generate the same code.
fn keep_part(module: LLVMModuleRef, part: usize, owners: &[usize]) {
    for ((function, _), &owner) in defined_functions(module).into_iter().zip(owners) {
        if owner != part {
            remove_body(function);
        }
    }
    if part == 0 {
        return;
    }
    for global in globals(module).filter(|&g| is_definition(g)).collect::<Vec<_>>() {
        unsafe { LLVMSetLinkage(global, LLVMLinkage::LLVMAvailableExternallyLinkage) };
    }
}

fn emit_part(bitcode: &[u8], part: usize, owners: &[usize], output: &Path) -> Result<(), String> {
    use inkwell::context::{AsContextRef, Context};
    use inkwell::memory_buffer::MemoryBuffer;
    use inkwell::module::Module;

    let context = Context::create();
    let module = unsafe {
        let buffer = LLVMCreateMemoryBufferWithMemoryRange(
            bitcode.as_ptr().cast(),
            bitcode.len(),
            c"lin_part".as_ptr(),
            0,
        );
        // The buffer borrows `bitcode`, and parsing copies what the module needs.
        let buffer = MemoryBuffer::new(buffer);
        let mut module = std::ptr::null_mut();
        if llvm_sys::bit_reader::LLVMParseBitcodeInContext2((&context).as_ctx_ref(), buffer.as_mut_ptr(), &mut module) != 0 {
            return Err("could not read the module back for code generation".to_string());
        }
        Module::new(module)
    };
    keep_part(module.as_mut_ptr(), part, owners);
    super::write_object(&module, output)
}

impl<'ctx> Codegen<'ctx> {
    /// How many objects `emit_split_objects` should write for this module. It depends on the module
    /// and on nothing else, so that a build gives the same binary on every machine. `limit` of one
    /// keeps the module whole.
    pub fn object_parts(&self, limit: Option<usize>) -> usize {
        let limit = limit.unwrap_or(MAX_PARTS).min(MAX_PARTS);
        if limit <= 1 {
            return 1;
        }
        let functions = defined_functions(self.module.as_mut_ptr());
        let instructions: usize = functions.iter().map(|&(_, n)| n).sum();
        (instructions / PART_INSTRUCTIONS).min(functions.len()).clamp(1, limit)
    }

    /// Emit the module as one object per path, the objects to be linked in the order of the paths.
    /// Leaves the module's local symbols renamed and hidden.
    pub fn emit_split_objects(&self, outputs: &[PathBuf]) -> Result<(), String> {
        let module = self.module.as_mut_ptr();
        let sizes: Vec<usize> = defined_functions(module).iter().map(|&(_, n)| n).collect();
        let owners = assign(&sizes, outputs.len());
        super::prepare_emission();
        let machine = super::target_machine()?;
        self.module.set_data_layout(&machine.get_target_data().get_data_layout());
        state_alignments(module);
        share_local_symbols(module);

        let buffer = self.module.write_bitcode_to_memory();
        let bitcode = buffer.as_slice();
        // `as_slice` counts the buffer's trailing NUL.
        let bitcode = &bitcode[..bitcode.len() - 1];

        let next = AtomicUsize::new(0);
        let failure = Mutex::new(None);
        let work = || loop {
            let part = next.fetch_add(1, Ordering::Relaxed);
            let Some(output) = outputs.get(part) else { return };
            if let Err(e) = emit_part(bitcode, part, &owners, output) {
                failure.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(e);
            }
        };
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        std::thread::scope(|scope| {
            // This thread works too. A thread that cannot be started leaves its parts to the others.
            for _ in 1..outputs.len().min(cores) {
                let _ = std::thread::Builder::new().stack_size(THREAD_STACK_BYTES).spawn_scoped(scope, work);
            }
            work();
        });
        match failure.into_inner().unwrap_or_else(|e| e.into_inner()) {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::assign;

    #[test]
    fn parts_are_contiguous_and_cover_every_item() {
        let owners = assign(&[10, 10, 100, 1, 1, 10, 10], 4);
        assert!(owners.windows(2).all(|w| w[0] <= w[1]));
        assert!(owners.iter().all(|&o| o < 4));
        assert_eq!(owners[0], 0);
    }

    #[test]
    fn equal_items_are_shared_equally() {
        assert_eq!(assign(&[5; 8], 4), [0, 0, 1, 1, 2, 2, 3, 3]);
    }
}
