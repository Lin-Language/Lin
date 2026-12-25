//! LLVM compiles one function holding a long list literal in far more than linear time, so a long
//! literal is built a part at a time, each part in a function of its own that is neither inlined nor
//! optimised (it mostly builds a table once), and the parts spread into the result. Values that are not written as literals are bound first, in order, where the literal
//! stands.

use lin_check::typed_ir::*;
use lin_check::types::Type;
use lin_common::Span;

/// The prefix of a part's function name, which codegen keeps from being inlined or optimised.
pub const PART_PREFIX: &str = "__literal_part";

/// The literal nodes a list must hold to be split. A shorter one is cheaper left whole: the parts
/// are joined by copying, which shows where the list is built in a hot loop.
const SPLIT_ABOVE: usize = 2048;
/// The literal nodes of one part.
const PART_NODES: usize = 256;

/// The nodes `e` is written with.
fn nodes(e: &TypedExpr) -> usize {
    match e {
        TypedExpr::MakeArray { elements, spreads, .. } if spreads.is_empty() => 1 + elements.iter().map(nodes).sum::<usize>(),
        TypedExpr::MakeObject { fields, spreads, computed_fields, .. } if spreads.is_empty() && computed_fields.is_empty() => {
            1 + fields.iter().map(|(_, v)| nodes(v)).sum::<usize>()
        }
        TypedExpr::Coerce { expr, .. } => nodes(expr),
        _ => 1,
    }
}

/// Whether codegen already builds `e`, an element of a `ty`, from static data.
fn is_static_data(e: &TypedExpr, ty: &Type) -> bool {
    match (ty, e) {
        (Type::Str | Type::StrLit(_), TypedExpr::StringLit(..)) => true,
        (Type::Array(inner), TypedExpr::MakeArray { elements, spreads, .. }) => {
            spreads.is_empty() && elements.iter().all(|e| is_static_data(e, inner))
        }
        (Type::Array(_), _) => false,
        (_, TypedExpr::IntLit(_, of, _) | TypedExpr::FloatLit(_, of, _)) => of == ty && ty.is_flat_scalar(),
        _ => false,
    }
}

/// A block that builds the list `[elements]` of type `ty` a part at a time, when it is long enough
/// to need it. `next_slot` is the module's next free local slot.
pub(crate) fn split(elements: &[TypedExpr], ty: &Type, span: Span, next_slot: &mut usize) -> Option<TypedExpr> {
    let Type::Array(element) = ty else { return None };
    let total: usize = elements.iter().map(nodes).sum();
    if elements.len() < 2 || total <= SPLIT_ABOVE || elements.iter().all(|e| is_static_data(e, element)) {
        return None;
    }
    // One part would be the same literal again.
    let ends = part_ends(elements);
    if ends.len() < 2 {
        return None;
    }
    let mut pass = Pass { next_slot };
    let mut stmts = Vec::new();
    let mut parts = Vec::new();
    let mut start = 0;
    for end in ends {
        let mut captures = Vec::new();
        let mut part = elements[start..end].to_vec();
        part.iter_mut().for_each(|element| pass.bind_computed(element, &mut stmts, &mut captures));
        start = end;
        let name = format!("{PART_PREFIX}_{}", pass.fresh());
        let function = part_function(name, part, captures, ty, span);
        // Called through a binding: a literal function called where it is written is inlined.
        let (bound, function_ty) = (pass.fresh(), function.ty());
        stmts.push(TypedStmt::Val { slot: bound, name: None, value: function, ty: function_ty.clone(), annotated: false, span });
        let func = Box::new(TypedExpr::LocalGet { slot: bound, ty: function_ty, span });
        let value = TypedExpr::Call { func, args: Vec::new(), result_type: ty.clone(), is_tail: false, partial: false, span };
        let slot = pass.fresh();
        stmts.push(TypedStmt::Val { slot, name: None, value, ty: ty.clone(), annotated: false, span });
        parts.push((0, TypedExpr::LocalGet { slot, ty: ty.clone(), span }));
    }
    let whole = TypedExpr::MakeArray { elements: Vec::new(), spreads: parts, ty: ty.clone(), span };
    Some(TypedExpr::Block { stmts, expr: Box::new(whole), ty: ty.clone(), span })
}

/// Where each part of `elements` ends.
fn part_ends(elements: &[TypedExpr]) -> Vec<usize> {
    let mut ends = Vec::new();
    let mut size = 0;
    for (i, element) in elements.iter().enumerate() {
        size += nodes(element);
        if size >= PART_NODES || i + 1 == elements.len() {
            ends.push(i + 1);
            size = 0;
        }
    }
    ends
}

/// A function of no parameters that returns the list of `elements`.
fn part_function(name: String, elements: Vec<TypedExpr>, captures: Vec<Capture>, ty: &Type, span: Span) -> TypedExpr {
    TypedExpr::Function {
        name: Some(name),
        params: Vec::new(),
        body: Box::new(TypedExpr::MakeArray { elements, spreads: Vec::new(), ty: ty.clone(), span }),
        ret_type: ty.clone(),
        captures,
        span,
        lambda_id: 0,
        thread_bound: false,
    }
}

struct Pass<'a> {
    next_slot: &'a mut usize,
}

impl Pass<'_> {
    fn fresh(&mut self) -> usize {
        *self.next_slot += 1;
        *self.next_slot - 1
    }

    /// Replace every part of `e` that is not a literal by a local bound to it in `stmts`.
    fn bind_computed(&mut self, e: &mut TypedExpr, stmts: &mut Vec<TypedStmt>, captures: &mut Vec<Capture>) {
        match e {
            TypedExpr::IntLit(..)
            | TypedExpr::FloatLit(..)
            | TypedExpr::StringLit(..)
            | TypedExpr::BoolLit(..)
            | TypedExpr::NullLit(..) => {}
            TypedExpr::MakeArray { elements, spreads, .. } if spreads.is_empty() => {
                elements.iter_mut().for_each(|c| self.bind_computed(c, stmts, captures))
            }
            TypedExpr::MakeObject { fields, spreads, computed_fields, .. } if spreads.is_empty() && computed_fields.is_empty() => {
                fields.iter_mut().for_each(|(_, c)| self.bind_computed(c, stmts, captures))
            }
            TypedExpr::Coerce { expr, .. } => self.bind_computed(expr, stmts, captures),
            _ => {
                let (slot, ty, span) = (self.fresh(), e.ty(), e.span());
                let value = std::mem::replace(e, TypedExpr::LocalGet { slot, ty: ty.clone(), span });
                stmts.push(TypedStmt::Val { slot, name: None, value, ty: ty.clone(), annotated: false, span });
                captures.push(Capture { name: format!("{PART_PREFIX}value_{slot}"), outer_slot: slot, is_mutable: false, ty });
            }
        }
    }
}
