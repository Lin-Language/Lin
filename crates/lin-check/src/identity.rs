//! The identity of a type: one value for every spelling of it.
//!
//! A recursive type is spelled by name, written out to any depth, or with its unions nested, and code
//! is lowered with a union of literals held as their base type while an alias body still spells it
//! out. Whatever asks whether two types are one type, to convert a value between them or to describe
//! it, asks here.

use crate::types::{memoised_identity, Type};

impl Type {
    /// A hash that two types share only when they hold the same values, or 0 when it cannot be told.
    /// A recursive type hashes the same wherever its expansion starts.
    pub fn identity(&self) -> u64 {
        memoised_identity(self, || TypeGraph::default().hash_of(self))
    }

    /// Whether `self` and `other` are known to be one type.
    pub fn is_same_type(&self, other: &Type) -> bool {
        self == other || matches!(self.identity(), id if id != 0 && id == other.identity())
    }
}

/// A type as a finite graph: an alias is its body, and a union's members are its node's children.
#[derive(Default)]
pub(crate) struct TypeGraph {
    nodes: Vec<(String, Vec<usize>)>,
    /// Nodes by the fingerprint of the type they were built for.
    index: std::collections::HashMap<u128, usize>,
}

/// The label of a union node, whose hash is its sole member's when it has one.
const UNION_LABEL: &str = "|";

/// How many levels of a type its identity tells apart.
const IDENTITY_DEPTH: usize = 32;

impl TypeGraph {
    fn hash_of(&mut self, ty: &Type) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let Some(root) = self.node(ty) else { return 0 };
        // Each node's hasher with its label already in it.
        let labelled: Vec<DefaultHasher> = self
            .nodes
            .iter()
            .map(|(label, _)| {
                let mut hasher = DefaultHasher::new();
                label.as_str().hash(&mut hasher);
                hasher
            })
            .collect();
        let finish = |node: usize, below: &[u64]| {
            let mut hasher = labelled[node].clone();
            below.hash(&mut hasher);
            hasher.finish()
        };
        let mut hashes: Vec<u64> = (0..self.nodes.len()).map(|node| finish(node, &[])).collect();
        let mut next = hashes.clone();
        let mut below: Vec<u64> = Vec::new();
        for _ in 0..IDENTITY_DEPTH {
            for (node, (label, children)) in self.nodes.iter().enumerate() {
                // A node with nothing below it holds the value it started with.
                if children.is_empty() && label != UNION_LABEL {
                    continue;
                }
                below.clear();
                below.extend(children.iter().map(|&c| hashes[c]));
                if label == UNION_LABEL {
                    below.sort_unstable();
                    below.dedup();
                    if let [only] = below[..] {
                        next[node] = only;
                        continue;
                    }
                }
                next[node] = finish(node, &below);
            }
            std::mem::swap(&mut hashes, &mut next);
        }
        hashes[root].max(1)
    }

    /// The node for `ty`, or `None` when part of it is unknown.
    fn node(&mut self, ty: &Type) -> Option<usize> {
        // Code is lowered with a union of literals held as their base type, while an alias body still
        // spells it out; both are one type.
        if let Type::Union(members) = ty {
            if members.iter().all(|m| matches!(m, Type::StrLit(_))) {
                return self.node(&Type::Str);
            }
            if let Some(base) = ty.int_lit_storage() {
                return self.node(&base);
            }
        }
        let key = ty.fingerprint();
        if let Some(&at) = self.index.get(&key) {
            return Some(at);
        }
        if let Type::Named(name) = ty {
            if let Some(body) = Type::alias_body(name).filter(|b| !matches!(b, Type::Union(_))) {
                let at = self.node(&body)?;
                self.index.insert(key, at);
                return Some(at);
            }
        }
        let at = self.nodes.len();
        self.nodes.push((String::new(), Vec::new()));
        self.index.insert(key, at);
        let (label, parts): (String, Vec<&Type>) = match ty {
            Type::TypeVar(_) => return None,
            Type::Array(element) => ("[".into(), vec![&**element]),
            Type::Map { key, value, .. } => ("<".into(), vec![&**key, &**value]),
            Type::FixedArray(members) => ("(".into(), members.iter().collect()),
            Type::Object { fields, .. } => {
                let mut names: Vec<&String> = fields.keys().collect();
                names.sort_unstable();
                (format!("{{{names:?}"), names.iter().map(|n| &fields[*n]).collect())
            }
            Type::Union(_) | Type::Named(_) => (UNION_LABEL.into(), Vec::new()),
            leaf => (format!("{leaf:?}"), Vec::new()),
        };
        let mut children = Vec::with_capacity(parts.len());
        for part in parts {
            children.push(self.node(part)?);
        }
        let label = match ty {
            Type::Union(_) | Type::Named(_) => {
                let mut members = Vec::new();
                self.members(ty, &mut Vec::new(), &mut members);
                for member in &members {
                    children.push(self.node(member)?);
                }
                match ty {
                    Type::Named(name) if members.is_empty() => name.clone(),
                    _ => label,
                }
            }
            _ => label,
        };
        self.nodes[at] = (label, children);
        Some(at)
    }

    /// The members of a union, through any aliases of unions among them.
    fn members(&self, ty: &Type, seen: &mut Vec<String>, out: &mut Vec<Type>) {
        match ty {
            Type::Union(members) => {
                for member in members {
                    match member {
                        Type::Union(_) => self.members(member, seen, out),
                        Type::Named(name) if matches!(Type::alias_body(name), Some(Type::Union(_))) => {
                            self.members(member, seen, out)
                        }
                        _ => out.push(member.clone()),
                    }
                }
            }
            Type::Named(name) if !seen.contains(name) => {
                if let Some(body) = Type::alias_body(name).filter(|b| matches!(b, Type::Union(_))) {
                    seen.push(name.clone());
                    self.members(&body, seen, out);
                }
            }
            _ => {}
        }
    }
}
