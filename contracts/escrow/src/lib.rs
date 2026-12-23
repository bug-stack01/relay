#![no_std]
//! RELAY escrow: pays agents per verified milestone and lets a stalled agent be replaced.
//! The verifier (RELAY's off-chain test runner) is trusted in this version.
use soroban_sdk::{
    contract, contracterror, contractevent, contractimpl, contracttype, token, Address, BytesN,
    Env, Vec,
};

const DAY: u32 = 17_280; // ledgers, at about 5 seconds each
const TTL_THRESHOLD: u32 = 7 * DAY;
const TTL_EXTEND: u32 = 30 * DAY;
const MAX_MILESTONES: u32 = 10;

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum Error {
    JobNotFound = 1,
    InvalidInput = 2,
    AlreadyAssigned = 3,
    NotAssigned = 4,
    WrongAgent = 5,
    WrongMilestone = 6,
    NotTimedOut = 7,
    DeadlinePassed = 8,
    DeadlineNotPassed = 9,
    JobClosed = 10,
}

#[contracttype]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Status {
    Open,
    Completed,
    Refunded,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Job {
    pub client: Address,
    pub verifier: Address,
    pub token: Address,
    pub amounts: Vec<i128>,
    pub next_milestone: u32,
    pub agent: Option<Address>,
    /// Unix seconds. Unpaid funds can be refunded after this.
    pub deadline: u64,
    /// Seconds an agent has to get the next milestone approved.
    pub timeout: u64,
    pub last_progress: u64,
    pub handover_hash: Option<BytesN<32>>,
    pub status: Status,
}

#[contracttype]
pub enum Key {
    NextId,
    Job(u64),
}

#[contractevent]
pub struct JobCreated {
    #[topic]
    pub job_id: u64,
    pub client: Address,
    pub total: i128,
}

#[contractevent]
pub struct AgentSet {
    #[topic]
    pub job_id: u64,
    pub agent: Address,
    pub handover_hash: Option<BytesN<32>>,
}

#[contractevent]
pub struct MilestonePaid {
    #[topic]
    pub job_id: u64,
    pub agent: Address,
    pub index: u32,
    pub amount: i128,
    pub result_hash: BytesN<32>,
}

#[contractevent]
pub struct Refunded {
    #[topic]
    pub job_id: u64,
    pub amount: i128,
}

#[contract]
pub struct RelayEscrow;

#[contractimpl]
impl RelayEscrow {
    /// Locks the full budget in the contract.
    pub fn create_job(
        env: Env,
        client: Address,
        verifier: Address,
        token: Address,
        amounts: Vec<i128>,
        deadline: u64,
        timeout: u64,
    ) -> Result<u64, Error> {
        client.require_auth();
        if amounts.is_empty()
            || amounts.len() > MAX_MILESTONES
            || timeout == 0
            || deadline <= env.ledger().timestamp()
        {
            return Err(Error::InvalidInput);
        }
        let mut total: i128 = 0;
        for amount in amounts.iter() {
            if amount <= 0 {
                return Err(Error::InvalidInput);
            }
            total = total.checked_add(amount).ok_or(Error::InvalidInput)?;
        }

        let job_id: u64 = env.storage().instance().get(&Key::NextId).unwrap_or(0);
        env.storage().instance().set(&Key::NextId, &(job_id + 1));
        env.storage()
            .instance()
            .extend_ttl(TTL_THRESHOLD, TTL_EXTEND);

        let job = Job {
            client: client.clone(),
            verifier,
            token: token.clone(),
            amounts,
            next_milestone: 0,
            agent: None,
            deadline,
            timeout,
            last_progress: 0,
            handover_hash: None,
            status: Status::Open,
        };
        save(&env, job_id, &job);
        token::Client::new(&env, &token).transfer(&client, &env.current_contract_address(), &total);
        JobCreated {
            job_id,
            client,
            total,
        }
        .publish(&env);
        Ok(job_id)
    }

    /// Sets the first agent.
    pub fn assign(env: Env, job_id: u64, agent: Address) -> Result<(), Error> {
        let mut job = load_open(&env, job_id)?;
        job.verifier.require_auth();
        check_deadline(&env, &job)?;
        if job.agent.is_some() {
            return Err(Error::AlreadyAssigned);
        }
        job.agent = Some(agent.clone());
        job.last_progress = env.ledger().timestamp();
        save(&env, job_id, &job);
        AgentSet {
            job_id,
            agent,
            handover_hash: None,
        }
        .publish(&env);
        Ok(())
    }

    /// Pays the current agent for the next milestone. A replaced agent is rejected.
    pub fn approve_milestone(
        env: Env,
        job_id: u64,
        agent: Address,
        index: u32,
        result_hash: BytesN<32>,
    ) -> Result<(), Error> {
        let mut job = load_open(&env, job_id)?;
        job.verifier.require_auth();
        check_deadline(&env, &job)?;
        let current = job.agent.clone().ok_or(Error::NotAssigned)?;
        if current != agent {
            return Err(Error::WrongAgent);
        }
        if index != job.next_milestone {
            return Err(Error::WrongMilestone);
        }
        let amount = job.amounts.get(index).ok_or(Error::WrongMilestone)?;

        job.next_milestone += 1;
        job.last_progress = env.ledger().timestamp();
        if job.next_milestone == job.amounts.len() {
            job.status = Status::Completed;
        }
        save(&env, job_id, &job);
        token::Client::new(&env, &job.token).transfer(
            &env.current_contract_address(),
            &agent,
            &amount,
        );
        MilestonePaid {
            job_id,
            agent,
            index,
            amount,
            result_hash,
        }
        .publish(&env);
        Ok(())
    }

    /// Replaces an agent that has timed out, recording the handover package hash.
    pub fn reassign(
        env: Env,
        job_id: u64,
        new_agent: Address,
        handover_hash: BytesN<32>,
    ) -> Result<(), Error> {
        let mut job = load_open(&env, job_id)?;
        job.verifier.require_auth();
        check_deadline(&env, &job)?;
        let current = job.agent.clone().ok_or(Error::NotAssigned)?;
        if current == new_agent {
            return Err(Error::InvalidInput);
        }
        if env.ledger().timestamp() < job.last_progress.saturating_add(job.timeout) {
            return Err(Error::NotTimedOut);
        }
        job.agent = Some(new_agent.clone());
        job.last_progress = env.ledger().timestamp();
        job.handover_hash = Some(handover_hash.clone());
        save(&env, job_id, &job);
        AgentSet {
            job_id,
            agent: new_agent,
            handover_hash: Some(handover_hash),
        }
        .publish(&env);
        Ok(())
    }

    /// Returns unpaid funds to the client once the deadline has passed.
    pub fn refund(env: Env, job_id: u64) -> Result<i128, Error> {
        let mut job = load_open(&env, job_id)?;
        job.client.require_auth();
        if env.ledger().timestamp() <= job.deadline {
            return Err(Error::DeadlineNotPassed);
        }
        let mut remaining: i128 = 0;
        for i in job.next_milestone..job.amounts.len() {
            remaining += job.amounts.get_unchecked(i);
        }
        job.status = Status::Refunded;
        save(&env, job_id, &job);
        token::Client::new(&env, &job.token).transfer(
            &env.current_contract_address(),
            &job.client,
            &remaining,
        );
        Refunded {
            job_id,
            amount: remaining,
        }
        .publish(&env);
        Ok(remaining)
    }

    pub fn get_job(env: Env, job_id: u64) -> Result<Job, Error> {
        env.storage()
            .persistent()
            .get(&Key::Job(job_id))
            .ok_or(Error::JobNotFound)
    }
}

fn load_open(env: &Env, job_id: u64) -> Result<Job, Error> {
    let job = RelayEscrow::get_job(env.clone(), job_id)?;
    if job.status != Status::Open {
        return Err(Error::JobClosed);
    }
    Ok(job)
}

fn check_deadline(env: &Env, job: &Job) -> Result<(), Error> {
    if env.ledger().timestamp() > job.deadline {
        return Err(Error::DeadlinePassed);
    }
    Ok(())
}

fn save(env: &Env, job_id: u64, job: &Job) {
    let key = Key::Job(job_id);
    env.storage().persistent().set(&key, job);
    env.storage()
        .persistent()
        .extend_ttl(&key, TTL_THRESHOLD, TTL_EXTEND);
}

#[cfg(test)]
mod test;
