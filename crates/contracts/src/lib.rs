//! Общие типы хоста, `ph` и Deck. Формат JSON совпадает с прежним хостом на .NET (camelCase),
//! поэтому новый `ph` говорит и со старым хостом, и с новым.

mod domains;
mod ids;
mod manifest;
mod site;
mod status;

pub use domains::{normalize_domain, DOMAIN_RULE};
pub use ids::{is_valid_id, ID_RULE};
pub use manifest::{ModuleManifest, MANIFEST_FILE};
pub use site::*;
pub use status::{states, ErrorResponse, HostStatus, ModuleStatus};
