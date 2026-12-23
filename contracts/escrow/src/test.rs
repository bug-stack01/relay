use super::*;
use soroban_sdk::{testutils::Address as _, testutils::Ledger, vec};

const USD: i128 = 10_000_000; // USDC has 7 decimals

struct Setup {
    env: Env,
    escrow: RelayEscrowClient<'static>,
    usdc: token::Client<'static>,
    client: Address,
    a: Address,
    b: Address,
    job: u64,
}

fn setup() -> Setup {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1_000);

    let asset = env.register_stellar_asset_contract_v2(Address::generate(&env));
    let usdc = token::Client::new(&env, &asset.address());
    let client = Address::generate(&env);
    token::StellarAssetClient::new(&env, &asset.address()).mint(&client, &(20 * USD));

    let id = env.register(RelayEscrow, ());
    let escrow = RelayEscrowClient::new(&env, &id);
    let verifier = Address::generate(&env);
    let amounts = vec![&env, 4 * USD, 8 * USD, 8 * USD];
    let job = escrow.create_job(&client, &verifier, &asset.address(), &amounts, &10_000, &60);

    let a = Address::generate(&env);
    let b = Address::generate(&env);
    Setup {
        env,
        escrow,
        usdc,
        client,
        a,
        b,
        job,
    }
}

fn hash(env: &Env) -> BytesN<32> {
    BytesN::from_array(env, &[7; 32])
}

#[test]
fn agent_b_finishes_after_agent_a_stalls() {
    let s = setup();
    let h = hash(&s.env);
    s.escrow.assign(&s.job, &s.a);
    s.escrow.approve_milestone(&s.job, &s.a, &0, &h);

    s.env.ledger().set_timestamp(1_060);
    s.escrow.reassign(&s.job, &s.b, &h);
    s.escrow.approve_milestone(&s.job, &s.b, &1, &h);
    s.escrow.approve_milestone(&s.job, &s.b, &2, &h);

    assert_eq!(s.usdc.balance(&s.a), 4 * USD);
    assert_eq!(s.usdc.balance(&s.b), 16 * USD);
    assert_eq!(s.escrow.get_job(&s.job).status, Status::Completed);
}

#[test]
fn cannot_replace_before_timeout() {
    let s = setup();
    s.escrow.assign(&s.job, &s.a);
    s.env.ledger().set_timestamp(1_059);
    let result = s.escrow.try_reassign(&s.job, &s.b, &hash(&s.env));
    assert_eq!(result, Err(Ok(Error::NotTimedOut)));
}

#[test]
fn replaced_agent_is_rejected() {
    let s = setup();
    let h = hash(&s.env);
    s.escrow.assign(&s.job, &s.a);
    s.env.ledger().set_timestamp(1_060);
    s.escrow.reassign(&s.job, &s.b, &h);
    let result = s.escrow.try_approve_milestone(&s.job, &s.a, &0, &h);
    assert_eq!(result, Err(Ok(Error::WrongAgent)));
}

#[test]
fn milestone_cannot_be_paid_twice() {
    let s = setup();
    let h = hash(&s.env);
    s.escrow.assign(&s.job, &s.a);
    s.escrow.approve_milestone(&s.job, &s.a, &0, &h);
    let result = s.escrow.try_approve_milestone(&s.job, &s.a, &0, &h);
    assert_eq!(result, Err(Ok(Error::WrongMilestone)));
}

#[test]
fn client_gets_unpaid_funds_after_deadline() {
    let s = setup();
    s.escrow.assign(&s.job, &s.a);
    s.escrow.approve_milestone(&s.job, &s.a, &0, &hash(&s.env));
    assert_eq!(
        s.escrow.try_refund(&s.job),
        Err(Ok(Error::DeadlineNotPassed))
    );

    s.env.ledger().set_timestamp(10_001);
    assert_eq!(s.escrow.refund(&s.job), 16 * USD);
    assert_eq!(s.usdc.balance(&s.client), 16 * USD);
    assert_eq!(s.escrow.try_refund(&s.job), Err(Ok(Error::JobClosed)));
}
