//! The part of Plopp (https://plopp.app) that the app and the tool share: what an app bundle is, how an app's pages,
//! storage and files are served, and the SDK in its pages. The `plopp` command line tool and the Plopp app use the
//! same code.
//! The API has no stability promise: it changes with the app.
pub mod files;
pub mod import;
pub mod manifest;
pub mod serve;
pub mod server;
pub mod store;
pub mod text;
pub mod site;

pub use files::{inside_library, Entry, Files, FilesError};
pub use manifest::{read_bundle, AppMeta, BundleError};
pub use serve::raise_open_file_limit;
pub use server::{new_token, outside_url, AppConfig, AppServer, Backend, CustomBackend, Local, Picker, UrlOpener, CHILD_FRAME_JS};
pub use store::{Change, Op, Source, Store, StoreError};
pub use text::plain_line;
pub use site::WebsiteDecl;
