use core::str::from_utf8;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

use candid::{
    decode_one, encode_args, encode_one, utils::ArgumentEncoder, CandidType, Deserialize, Principal,
};
use pocket_ic::{common::rest::RawMessageId, PocketIc};
use serde::de::DeserializeOwned;

/// Common methods for interacting with a canister using `PocketIc`.
pub trait PicCanisterTrait {
    /// A shared `PocketIc` instance.
    ///
    /// Note: `PocketIc` uses interior mutability for query and update calls.  No external mut
    /// annotation or locks appear to be necessary.
    fn pic(&self) -> Arc<PocketIc>;

    /// The ID of this canister.
    fn canister_id(&self) -> Principal;

    /// Makes an update call to the canister.
    fn update<T, A>(&self, caller: Principal, method: &str, arg: A) -> Result<T, String>
    where
        T: for<'a> Deserialize<'a> + CandidType,
        A: ArgumentEncoder,
    {
        let bytes = self
            .pic()
            .update_call(
                self.canister_id(),
                caller,
                method,
                encode_args(arg).unwrap(),
            )
            .map_err(|e| {
                format!(
                    "Update call error. RejectionCode: {:?}, Error: {}",
                    e.reject_code, e.reject_message
                )
            })?;
        decode_one(&bytes).map_err(|e| format!("Decoding failed: {e}"))
    }

    /// Makes a query call to the canister.
    fn query<T, A>(&self, caller: Principal, method: &str, arg: A) -> Result<T, String>
    where
        T: for<'a> Deserialize<'a> + CandidType,
        A: ArgumentEncoder,
    {
        let bytes = self
            .pic()
            .query_call(
                self.canister_id(),
                caller,
                method,
                encode_args(arg).unwrap(),
            )
            .map_err(|e| {
                format!(
                    "Query call error. RejectionCode: {:?}, Error: {}",
                    e.reject_code, e.reject_message
                )
            })?;
        decode_one(&bytes).map_err(|_| "Decoding failed".to_owned())
    }

    fn workspace_dir() -> PathBuf {
        let output = Command::new(env!("CARGO"))
            .arg("locate-project")
            .arg("--workspace")
            .arg("--message-format=plain")
            .output()
            .unwrap()
            .stdout;
        let cargo_path = Path::new(from_utf8(&output).unwrap().trim());
        cargo_path.parent().unwrap().to_path_buf()
    }

    /// The path to a typical Cargo Wasm build.
    fn cargo_wasm_path(name: &str) -> String {
        let workspace_dir = Self::workspace_dir();
        workspace_dir
            .join("target/wasm32-unknown-unknown/release")
            .join(name)
            .with_extension("wasm")
            .to_str()
            .unwrap()
            .to_owned()
    }
}

/// Lets rounds pass until `done`, for a call submitted without waiting for
/// its reply.
pub fn tick_until(pic: &PocketIc, done: impl Fn() -> bool) {
    for _ in 0..300 {
        if done() {
            return;
        }
        pic.tick();
    }
    panic!("300 rounds were not enough");
}

/// A typical canister running on `PocketIC`.
pub struct PicCanister {
    pub pic: Arc<PocketIc>,
    pub canister_id: Principal,
}

impl PicCanister {
    /// Sends a call and does not wait for it: [`Self::reply`] does.
    pub fn submit(&self, caller: Principal, method: &str, arg: impl CandidType) -> RawMessageId {
        let arg = encode_one(arg).expect("encode");
        self.pic
            .submit_call(self.canister_id, caller, method, arg)
            .expect("submit the call")
    }

    pub fn reply<R: CandidType + DeserializeOwned>(&self, message: RawMessageId) -> R {
        let reply = self.pic.await_call(message).expect("the call answers");
        decode_one(&reply).expect("decode")
    }

    /// Upgrades the canister to the cargo build of `wasm_name`, with `()`
    /// as argument. `sender` must be a controller (`None` is the default
    /// controller of a canister whose controllers were never set).
    pub fn upgrade(&self, wasm_name: &str, sender: Option<Principal>) -> Result<(), String> {
        let wasm_path = Self::cargo_wasm_path(wasm_name);
        let wasm_bytes =
            fs::read(&wasm_path).map_err(|e| format!("Could not read {wasm_path}: {e}"))?;
        self.pic
            .upgrade_canister(
                self.canister_id,
                wasm_bytes,
                encode_one(()).unwrap(),
                sender,
            )
            .map_err(|e| format!("Upgrade failed: {e:?}"))
    }
}

impl PicCanisterTrait for PicCanister {
    /// The shared `PocketIc` instance.
    fn pic(&self) -> Arc<PocketIc> {
        self.pic.clone()
    }

    /// The ID of this canister.
    fn canister_id(&self) -> Principal {
        self.canister_id
    }
}

/// Installs a canister on `PocketIC` from its cargo build.
///
/// ```
/// let pic = Arc::new(PocketIc::new());
/// let escrow = PicCanisterBuilder::new("escrow")
///     .with_controllers(vec![admin])
///     .deploy_to(&pic);
/// ```
#[derive(Debug)]
pub struct PicCanisterBuilder {
    wasm_path: String,
    /// `None` keeps the default controller of `PocketIc`.
    controllers: Option<Vec<Principal>>,
}

impl PicCanisterBuilder {
    /// Cycles a canister is created with.
    const CYCLES: u128 = 2_000_000_000_000;

    pub fn new(wasm_name: &str) -> Self {
        Self {
            wasm_path: PicCanister::cargo_wasm_path(wasm_name),
            controllers: None,
        }
    }

    pub fn with_controllers(mut self, controllers: Vec<Principal>) -> Self {
        self.controllers = Some(controllers);
        self
    }

    pub fn deploy_to(self, pic: &Arc<PocketIc>) -> PicCanister {
        let wasm_bytes = fs::read(&self.wasm_path)
            .unwrap_or_else(|_| panic!("Could not find the wasm: {}", self.wasm_path));
        let canister_id = pic.create_canister();
        pic.add_cycles(canister_id, Self::CYCLES);
        pic.install_canister(canister_id, wasm_bytes, encode_one(()).unwrap(), None);
        if let Some(controllers) = self.controllers {
            pic.set_controllers(canister_id, None, controllers)
                .expect("Test setup error: Failed to set controllers");
        }
        PicCanister {
            pic: pic.clone(),
            canister_id,
        }
    }
}
