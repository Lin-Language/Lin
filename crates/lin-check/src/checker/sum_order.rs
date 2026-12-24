//! Which recursive unions may be laid out as packed sums, decided from the order of declaration.
//!
//! The rule is about sharing. A record read out of a boxed union is the record the union holds, so a
//! write to it reaches the union; one read out of a packed sum is a copy. A recursive union is
//! therefore packed only where every program writing through it keeps its meaning: its variants are
//! records, the records it recurses through are declared before it, and no cycle among them avoids a
//! union. Otherwise it is boxed, however it is spelled.

use lin_parse::ast::{Module, Stmt, TypeExpr};
use std::collections::{HashMap, HashSet};

struct Decls<'a> {
    /// Each non-generic or generic declaration of the module, with its position.
    by_name: HashMap<&'a str, (usize, &'a TypeExpr)>,
}

/// The names `ty` mentions.
fn mentions<'a>(ty: &'a TypeExpr, out: &mut Vec<&'a str>) {
    match ty {
        TypeExpr::Named(n, _) => out.push(n),
        TypeExpr::Generic(n, args, _) => {
            out.push(n);
            args.iter().for_each(|a| mentions(a, out));
        }
        TypeExpr::Array(t, _) | TypeExpr::KeyOf(t, _) => mentions(t, out),
        TypeExpr::FixedArray(ts, _)
        | TypeExpr::Union(ts, _)
        | TypeExpr::Intersection(ts, _)
        | TypeExpr::TaggedUnion(ts, _) => ts.iter().for_each(|t| mentions(t, out)),
        TypeExpr::Function(params, ret, _) => {
            params.iter().for_each(|t| mentions(t, out));
            mentions(ret, out);
        }
        TypeExpr::Object(fields, _) => fields.iter().for_each(|(_, t)| mentions(t, out)),
        TypeExpr::IndexSig(k, v, _) | TypeExpr::Index(k, v, _) => {
            mentions(k, out);
            mentions(v, out);
        }
        TypeExpr::StringLit(..) | TypeExpr::IntLit(..) => {}
    }
}

fn members(ty: &TypeExpr) -> Option<&[TypeExpr]> {
    match ty {
        TypeExpr::Union(ms, _) | TypeExpr::TaggedUnion(ms, _) => Some(ms),
        _ => None,
    }
}

impl<'a> Decls<'a> {
    fn new(module: &'a Module) -> Self {
        let by_name = module
            .statements
            .iter()
            .enumerate()
            .filter_map(|(at, stmt)| match stmt {
                Stmt::TypeDecl { name, body, .. } => Some((name.as_str(), (at, body))),
                _ => None,
            })
            .collect();
        Decls { by_name }
    }

    fn uses(&self, name: &str) -> Vec<&'a str> {
        let mut out = Vec::new();
        if let Some((_, body)) = self.by_name.get(name) {
            mentions(body, &mut out);
        }
        out.retain(|n| self.by_name.contains_key(n));
        out
    }

    fn reachable(&self, from: &'a str) -> HashSet<&'a str> {
        let mut seen = HashSet::new();
        let mut todo = self.uses(from);
        while let Some(n) = todo.pop() {
            if seen.insert(n) {
                todo.extend(self.uses(n));
            }
        }
        seen
    }

    fn is_union(&self, name: &str) -> bool {
        self.by_name.get(name).is_some_and(|(_, body)| members(body).is_some())
    }

    fn is_record(&self, ty: &TypeExpr) -> bool {
        match ty {
            TypeExpr::Object(..) | TypeExpr::Intersection(..) => true,
            TypeExpr::Named(n, _) => self.by_name.get(n.as_str()).is_none_or(|(_, body)| {
                matches!(body, TypeExpr::Object(..) | TypeExpr::Intersection(..) | TypeExpr::Generic(..))
            }),
            TypeExpr::Generic(..) => true,
            _ => false,
        }
    }

    /// Whether some cycle among the records `within` passes through no union.
    fn has_record_cycle(&self, within: &HashSet<&'a str>) -> bool {
        within.iter().filter(|n| !self.is_union(n)).any(|&start| {
            let mut seen = HashSet::new();
            let mut todo: Vec<&str> = self.uses(start).into_iter().filter(|n| *n != start).collect();
            while let Some(n) = todo.pop() {
                if n == start {
                    return true;
                }
                if !self.is_union(n) && seen.insert(n) {
                    todo.extend(self.uses(n));
                }
            }
            false
        })
    }

    fn may_pack(&self, union: &'a str, deciding: &mut HashSet<&'a str>) -> bool {
        if !deciding.insert(union) {
            return true;
        }
        let reach = self.reachable(union);
        let cyclic: Vec<&str> = reach.iter().copied().filter(|n| self.reachable(n).contains(n)).collect();
        if cyclic.is_empty() {
            return true;
        }
        let Some((at, body)) = self.by_name.get(union).copied() else { return true };
        members(body).is_some_and(|ms| ms.iter().all(|m| self.is_record(m)))
            && !self.has_record_cycle(&reach)
            && cyclic.iter().all(|&n| {
                if n == union {
                    true
                } else if self.is_union(n) {
                    self.may_pack(n, deciding)
                } else {
                    let (declared, body) = self.by_name[n];
                    declared < at && matches!(body, TypeExpr::Object(..) | TypeExpr::Intersection(..))
                }
            })
    }
}

/// The unions of `module`, under each name that spells them, which are to stay boxed.
pub(super) fn boxed_unions(module: &Module) -> HashSet<&str> {
    let decls = Decls::new(module);
    decls
        .by_name
        .keys()
        .copied()
        .filter(|&name| {
            // A synonym or a nullable alias follows the union it names.
            let mut target = name;
            let mut seen = HashSet::new();
            while seen.insert(target) {
                let Some((_, body)) = decls.by_name.get(target) else { break };
                let named = match body {
                    TypeExpr::Named(n, _) => Some(n),
                    body => match members(body) {
                        Some([TypeExpr::Named(n, _), TypeExpr::Named(null, _)]) if null == "Null" => Some(n),
                        Some([TypeExpr::Named(null, _), TypeExpr::Named(n, _)]) if null == "Null" => Some(n),
                        _ => None,
                    },
                };
                match named.filter(|n| decls.by_name.contains_key(n.as_str())) {
                    Some(n) => target = n,
                    None => break,
                }
            }
            decls.is_union(target) && !decls.may_pack(target, &mut HashSet::new())
        })
        .collect()
}
