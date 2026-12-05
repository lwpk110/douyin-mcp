pub mod error;
pub mod models;

pub use error::CommonError;
pub use models::*;

/// Official Douyin Open CLI usage guide URL surfaced during QR authentication.
pub const OFFICIAL_CLI_GUIDE_URL: &str =
    "https://lf3-cdn-tos.draftstatic.com/obj/ies-hotsoon-draft/microapp/86028a46-aa98-44d8-96eb-7b6add11cbe9.html";
