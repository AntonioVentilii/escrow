//! Who may call each endpoint at all, before its own checks.

use candid::Principal;
use escrow::api::deals::results::DealView;

use crate::utils::{
    pic_canister::{PicCanister, PicCanisterTrait},
    setup::{escrow_alone, payer},
};

/// What anyone may read without signing in: the ICRC-7 collection and the
/// terms a deal is created on.
const OPEN: [&str; 2] = ["get_fees", "list_allowed_ledgers"];

/// Every method in the Candid interface, so that a new endpoint is covered
/// without being named here.
fn methods() -> Vec<&'static str> {
    let service = include_str!("../../escrow.did")
        .split_once("\nservice : ")
        .expect("the interface has a service")
        .1;
    let methods: Vec<_> = service
        .lines()
        .filter_map(|line| line.strip_prefix('\t')?.split_once(" : (").map(|m| m.0))
        .filter(|name| name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        .collect();
    assert!(methods.contains(&"create_deal") && methods.contains(&"icrc7_transfer"));
    methods
}

fn is_open(method: &str) -> bool {
    OPEN.contains(&method)
        || (method != "icrc7_transfer"
            && (method.starts_with("icrc7_") || method.starts_with("icrc10_")))
}

fn is_for_controllers(method: &str) -> bool {
    method.starts_with("admin_") || ["config", "update_config"].contains(&method)
}

const ANONYMOUS: &str = "Anonymous caller not authorised";

/// The methods among `asked` that do not refuse `caller` with `reason`. The
/// guard runs before the arguments are read, so none are needed.
fn not_refused<'a>(
    escrow: &PicCanister,
    caller: Principal,
    asked: impl Iterator<Item = &'a str>,
    reason: &str,
) -> Vec<&'a str> {
    asked
        .filter(|method| {
            let reply: Result<DealView, String> = escrow.update(caller, method, ());
            !reply.is_err_and(|error| error.contains(reason))
        })
        .collect()
}

#[test]
fn every_other_endpoint_refuses_an_anonymous_caller() {
    let (_pic, escrow) = escrow_alone();
    let signed_in = methods()
        .into_iter()
        .filter(|m| !is_open(m) && !is_for_controllers(m));
    assert_eq!(
        not_refused(&escrow, Principal::anonymous(), signed_in, ANONYMOUS),
        Vec::<&str>::new()
    );
}

#[test]
fn every_public_read_answers_an_anonymous_caller() {
    let (_pic, escrow) = escrow_alone();
    let open: Vec<_> = methods().into_iter().filter(|m| is_open(m)).collect();
    assert_eq!(
        not_refused(
            &escrow,
            Principal::anonymous(),
            open.iter().copied(),
            ANONYMOUS
        ),
        open
    );
}

#[test]
fn only_a_controller_reaches_the_admin_endpoints() {
    let (_pic, escrow) = escrow_alone();
    let admin_only = methods().into_iter().filter(|m| is_for_controllers(m));
    assert_eq!(
        not_refused(&escrow, payer(), admin_only, "Caller is not a controller"),
        Vec::<&str>::new()
    );
}
