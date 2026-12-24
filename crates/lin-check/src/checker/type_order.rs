use std::collections::HashSet;

use lin_parse::ast::{Module, Stmt, TypeExpr};

use super::poisoned::mentions;
use super::Checker;

struct Decl<'m> {
    stmt: &'m Stmt,
    name: &'m str,
    params: &'m [String],
    body: &'m TypeExpr,
}

impl Checker {
    /// The module's type declarations in the order to resolve them: source order, except that a
    /// generic one comes before whatever uses it, since instantiating it needs its body.
    pub(super) fn type_decls_in_order<'m>(&mut self, module: &'m Module) -> Vec<&'m Stmt> {
        let decls: Vec<Decl<'m>> = module
            .statements
            .iter()
            .filter_map(|stmt| {
                let Stmt::TypeDecl { name, params, body, .. } = stmt else { return None };
                Some(Decl { stmt, name, params, body })
            })
            .collect();
        let uses: Vec<Vec<usize>> = decls
            .iter()
            .map(|d| {
                (0..decls.len())
                    .filter(|&j| {
                        let other = decls[j].name;
                        !d.params.iter().any(|p| p == other) && mentions(d.body, &|name| name == other)
                    })
                    .collect()
            })
            .collect();
        let generic = |i: usize| !decls[i].params.is_empty();
        self.cyclic_generics = (0..decls.len())
            .filter(|&i| generic(i))
            .filter(|&i| {
                let mut seen = HashSet::new();
                let mut work = vec![i];
                while let Some(from) = work.pop() {
                    for &j in uses[from].iter().filter(|&&j| generic(j)) {
                        if j == i {
                            return true;
                        }
                        if seen.insert(j) {
                            work.push(j);
                        }
                    }
                }
                false
            })
            .map(|i| decls[i].name.to_string())
            .collect();

        let mut order = Vec::with_capacity(decls.len());
        let mut entered = vec![false; decls.len()];
        for start in 0..decls.len() {
            // Depth first without recursion: each entry is visited once to queue what it needs and
            // once more to be placed after it.
            let mut work = vec![(start, false, false)];
            while let Some((i, needed_early, place)) = work.pop() {
                if place {
                    order.push(decls[i].stmt);
                } else if !std::mem::replace(&mut entered[i], true) {
                    work.push((i, needed_early, true));
                    for &j in uses[i].iter().rev() {
                        if generic(j) || (generic(i) && needed_early) {
                            work.push((j, true, false));
                        }
                    }
                }
            }
        }
        order
    }
}
