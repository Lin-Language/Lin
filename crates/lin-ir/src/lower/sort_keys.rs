//! Comparators that order their two arguments by several keys read from them, found by evaluating the
//! body for every way the keys can stand to each other. The runtime then sorts by the keys themselves.

use lin_check::typed_ir::{TypedExpr, TypedParam, TypedStmt};
use lin_check::types::Type;
use lin_parse::ast::{BinOp, UnaryOp};
use std::cmp::Ordering;
use std::collections::HashMap;

/// The runtime takes this many key columns.
pub(crate) const MAX_KEYS: usize = 4;

/// One key of a comparator, most significant first.
#[derive(Clone)]
pub(crate) struct SortKey {
    /// The comparator parameter `read` reads.
    pub(crate) param: TypedParam,
    pub(crate) read: TypedExpr,
    pub(crate) ty: Type,
    pub(crate) descending: bool,
    /// The comparator subtracts two of these, which wraps when they are too far apart.
    pub(crate) difference: bool,
}

/// Note `stmt` in `keys`, by slot, when it binds an immutable name to such a comparator.
pub(crate) fn note(stmt: &TypedStmt, keys: &mut HashMap<usize, Vec<SortKey>>) {
    let TypedStmt::Val { slot, value: TypedExpr::Function { params, body, .. }, .. } = stmt else { return };
    if let Some(found) = sort_keys(params, body) {
        keys.insert(*slot, found);
    }
}

/// [`sort_keys`] of a comparator written at the call, or named by a `val` that [`note`] saw.
pub(crate) fn of_comparator(cmp: &TypedExpr, keys: &HashMap<usize, Vec<SortKey>>) -> Option<Vec<SortKey>> {
    match cmp {
        TypedExpr::Function { params, body, .. } => sort_keys(params, body),
        TypedExpr::LocalGet { slot, .. } => keys.get(slot).cloned(),
        _ => None,
    }
}

#[derive(Clone, PartialEq)]
enum Segment {
    Field(String),
    Position(i64),
}

#[derive(Clone)]
struct Read {
    /// Which parameter is read.
    side: usize,
    path: Vec<Segment>,
    expr: TypedExpr,
}

#[derive(Clone)]
enum Value {
    Constant(i64),
    /// A difference of two keys: only its sign is known.
    Sign(Ordering),
    Bool(bool),
    /// A parameter, or a field reached from one.
    Read(Box<Read>),
    Null,
}

enum Step {
    Value(Value),
    Return(Value),
}

struct Seen {
    path: Vec<Segment>,
    /// The key as first read, from parameter `side`.
    side: usize,
    read: TypedExpr,
    difference: bool,
}

struct Case<'a> {
    params: &'a [TypedParam],
    keys: Vec<Seen>,
    /// For each key, how the first argument's stands to the second's, and for a `Boolean` key the two.
    stands: Vec<(Ordering, [bool; 2])>,
    locals: HashMap<usize, Value>,
}

/// The ways two keys of type `ty` can stand to each other.
fn ways(ty: &Type) -> Vec<(Ordering, [bool; 2])> {
    if *ty == Type::Bool {
        [[false, false], [true, true], [false, true], [true, false]].map(|[a, b]| (a.cmp(&b), [a, b])).to_vec()
    } else {
        [Ordering::Equal, Ordering::Less, Ordering::Greater].map(|o| (o, [false; 2])).to_vec()
    }
}

fn is_key_type(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Bool
            | Type::Int8
            | Type::Int16
            | Type::Int32
            | Type::Int64
            | Type::UInt8
            | Type::UInt16
            | Type::UInt32
            | Type::UInt64
            | Type::Float32
            | Type::Float64
            | Type::Str
    )
}

/// The keys of a comparator over `params` with this `body`, when its result is positive exactly where
/// the first argument comes after the second in the order of those keys. A merge sort asks nothing
/// else of it, so a stable sort by the keys gives the same list.
fn sort_keys(params: &[TypedParam], body: &TypedExpr) -> Option<Vec<SortKey>> {
    if params.len() != 2 || params.iter().any(|p| p.default.is_some()) {
        return None;
    }
    let mut case = Case { params, keys: Vec::new(), stands: Vec::new(), locals: HashMap::new() };
    // Every combination of the keys known so far; a run that meets another key starts again.
    let results = loop {
        let known = case.keys.len();
        let choices: Vec<_> = case.keys.iter().map(|k| ways(&k.read.ty())).collect();
        let combinations: usize = choices.iter().map(Vec::len).product();
        let mut results = Vec::with_capacity(combinations);
        for combination in 0..combinations {
            let mut rest = combination;
            case.stands = choices
                .iter()
                .map(|c| {
                    let chosen = c[rest % c.len()];
                    rest /= c.len();
                    chosen
                })
                .collect();
            case.locals.clear();
            let positive = match case.run(body)? {
                Step::Value(v) | Step::Return(v) => match v {
                    Value::Constant(v) => v > 0,
                    Value::Sign(o) => o.is_gt(),
                    _ => return None,
                },
            };
            if case.keys.len() != known {
                break;
            }
            results.push((case.stands.iter().map(|s| s.0).collect::<Vec<_>>(), positive));
        }
        if case.keys.len() == known {
            break results;
        }
    };

    // Take the keys from the most significant: one that alone decides wherever it differs while all
    // those before it are equal.
    let mut order: Vec<(usize, bool)> = Vec::new();
    let mut rows: Vec<&(Vec<Ordering>, bool)> = results.iter().collect();
    loop {
        let next = (0..case.keys.len()).filter(|k| !order.iter().any(|o| o.0 == *k)).find_map(|k| {
            [false, true].into_iter().find_map(|descending| {
                let after = if descending { Ordering::Less } else { Ordering::Greater };
                rows.iter()
                    .all(|(stands, positive)| stands[k].is_eq() || *positive == (stands[k] == after))
                    .then_some((k, descending))
            })
        });
        let Some((k, descending)) = next else { break };
        order.push((k, descending));
        rows.retain(|(stands, _)| stands[k].is_eq());
    }
    if order.is_empty() || rows.iter().any(|(_, positive)| *positive) {
        return None;
    }
    Some(
        order
            .into_iter()
            .map(|(k, descending)| {
                let seen = &case.keys[k];
                SortKey {
                    param: params[seen.side].clone(),
                    ty: seen.read.ty(),
                    read: seen.read.clone(),
                    descending,
                    difference: seen.difference,
                }
            })
            .collect(),
    )
}

impl Case<'_> {
    fn run(&mut self, e: &TypedExpr) -> Option<Step> {
        let value = match e {
            TypedExpr::IntLit(v, ..) => Value::Constant(*v),
            TypedExpr::BoolLit(v, _) => Value::Bool(*v),
            TypedExpr::NullLit(_) => Value::Null,
            TypedExpr::Coerce { expr, from, to, .. } if from == to || (from.is_integer() && to.is_integer()) => {
                match self.run(expr)? {
                    Step::Value(Value::Read(_)) if from != to => return None,
                    step => return Some(step),
                }
            }
            TypedExpr::LocalGet { slot, .. } => match self.params.iter().position(|p| p.slot == *slot) {
                Some(side) => Value::Read(Box::new(Read { side, path: Vec::new(), expr: e.clone() })),
                None => self.locals.get(slot)?.clone(),
            },
            TypedExpr::FieldGet { object, field, .. } => {
                let mut object_read = self.read(object)?;
                object_read.path.push(Segment::Field(field.clone()));
                let mut expr = e.clone();
                let TypedExpr::FieldGet { object, .. } = &mut expr else { unreachable!() };
                **object = object_read.expr;
                Value::Read(Box::new(Read { expr, ..object_read }))
            }
            TypedExpr::Index { object, key, .. } => {
                let mut object_read = self.read(object)?;
                let segment = match key.as_ref() {
                    TypedExpr::StringLit(name, ..) if Type::sealed_fields(&object.ty()).is_some() => {
                        Segment::Field(name.clone())
                    }
                    TypedExpr::IntLit(at, ..) => match object.ty() {
                        Type::FixedArray(parts) if (0..parts.len() as i64).contains(at) => Segment::Position(*at),
                        _ => return None,
                    },
                    _ => return None,
                };
                object_read.path.push(segment);
                let mut expr = e.clone();
                let TypedExpr::Index { object, .. } = &mut expr else { unreachable!() };
                **object = object_read.expr;
                Value::Read(Box::new(Read { expr, ..object_read }))
            }
            TypedExpr::UnaryOp { op: UnaryOp::Not, operand, .. } => Value::Bool(!self.holds(operand)?),
            TypedExpr::BinaryOp { left, op: BinOp::And, right, .. } => Value::Bool(self.holds(left)? && self.holds(right)?),
            TypedExpr::BinaryOp { left, op: BinOp::Or, right, .. } => Value::Bool(self.holds(left)? || self.holds(right)?),
            TypedExpr::BinaryOp { left, op, right, result_type, .. } => {
                let (Step::Value(l), Step::Value(r)) = (self.run(left)?, self.run(right)?) else { return None };
                self.binary(*op, l, r, result_type)?
            }
            TypedExpr::If { cond, then_br, else_br, .. } => {
                return if self.holds(cond)? { self.run(then_br) } else { self.run(else_br) };
            }
            TypedExpr::Block { stmts, expr, .. } => {
                for stmt in stmts {
                    match stmt {
                        TypedStmt::Expr(e) => {
                            if let Step::Return(v) = self.run(e)? {
                                return Some(Step::Return(v));
                            }
                        }
                        TypedStmt::Val { slot, value, .. } => {
                            let Step::Value(value) = self.run(value)? else { return None };
                            self.locals.insert(*slot, value);
                        }
                        _ => return None,
                    }
                }
                return self.run(expr);
            }
            TypedExpr::Return { value, .. } => {
                return match self.run(value)? {
                    Step::Value(v) | Step::Return(v) => Some(Step::Return(v)),
                };
            }
            _ => return None,
        };
        Some(Step::Value(value))
    }

    fn read(&mut self, e: &TypedExpr) -> Option<Read> {
        match self.run(e)? {
            Step::Value(Value::Read(read)) => Some(*read),
            _ => None,
        }
    }

    fn holds(&mut self, e: &TypedExpr) -> Option<bool> {
        match self.run(e)? {
            Step::Value(Value::Bool(b)) => Some(b),
            // A `Boolean` key read as a condition.
            Step::Value(Value::Read(read)) if read.expr.ty() == Type::Bool => {
                let k = self.key(&read)?;
                Some(self.stands.get(k).is_some_and(|s| s.1[read.side]))
            }
            _ => None,
        }
    }

    /// The index of the key `read` reads, noted if it is new.
    fn key(&mut self, read: &Read) -> Option<usize> {
        if let Some(k) = self.keys.iter().position(|k| k.path == read.path) {
            return Some(k);
        }
        if self.keys.len() == MAX_KEYS || !is_key_type(&read.expr.ty()) {
            return None;
        }
        self.keys.push(Seen { path: read.path.clone(), side: read.side, read: read.expr.clone(), difference: false });
        Some(self.keys.len() - 1)
    }

    /// How two reads of one key stand, from parameter 0's side or parameter 1's.
    fn compare(&mut self, l: &Read, r: &Read) -> Option<(usize, Ordering)> {
        if l.path != r.path || l.expr.ty() != r.expr.ty() {
            return None;
        }
        let k = self.key(l)?;
        // A key met for the first time has no entry yet; the run is repeated.
        let stands = self.stands.get(k).map_or(Ordering::Equal, |s| s.0);
        Some((
            k,
            match (l.side, r.side) {
                (0, 1) => stands,
                (1, 0) => stands.reverse(),
                _ => Ordering::Equal,
            },
        ))
    }

    fn binary(&mut self, op: BinOp, l: Value, r: Value, result_type: &Type) -> Option<Value> {
        let order = match (&l, &r) {
            (Value::Read(l), Value::Read(r)) => {
                if l.side == r.side && l.expr.ty() == Type::Bool {
                    return None;
                }
                let (k, order) = self.compare(l, r)?;
                if op == BinOp::Sub {
                    if l.expr.ty() != Type::Int32 || *result_type != Type::Int32 {
                        return None;
                    }
                    self.keys[k].difference = true;
                    return Some(Value::Sign(order));
                }
                if l.expr.ty() == Type::Bool && !matches!(op, BinOp::Eq | BinOp::NotEq) {
                    return None;
                }
                order
            }
            (Value::Constant(l), Value::Constant(r)) => match op {
                BinOp::Add => return Some(Value::Constant(l.checked_add(*r)?)),
                BinOp::Sub => return Some(Value::Constant(l.checked_sub(*r)?)),
                _ => l.cmp(r),
            },
            (Value::Constant(0), Value::Sign(o)) if op == BinOp::Sub => return Some(Value::Sign(o.reverse())),
            (Value::Sign(o), Value::Constant(0)) => *o,
            (Value::Constant(0), Value::Sign(o)) => o.reverse(),
            _ => return None,
        };
        Some(Value::Bool(match op {
            BinOp::Lt => order.is_lt(),
            BinOp::LtEq => order.is_le(),
            BinOp::Gt => order.is_gt(),
            BinOp::GtEq => order.is_ge(),
            BinOp::Eq => order.is_eq(),
            BinOp::NotEq => order.is_ne(),
            _ => return None,
        }))
    }
}
