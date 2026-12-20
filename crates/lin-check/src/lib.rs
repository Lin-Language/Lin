pub mod checker;
pub mod classify;
pub mod compat;
pub mod env;
pub mod exhaustiveness;
pub mod lambda_set_stats;
pub mod program_check;
pub mod resolve;
pub mod signature;
pub mod typed_ir;
pub mod types;
pub mod widen;
pub mod zonk;

pub use checker::same_record::replaced_exports;
pub use checker::{dynamic_container_record_item_bind, integer_range, weak_anyval_bind, Checker};
pub use signature::ModuleSignature;
pub use typed_ir::TypedModule;
pub use types::Type;
