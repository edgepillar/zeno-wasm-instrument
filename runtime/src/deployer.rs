//! Calls to `WASM_DEPLOYER`. Follows `deployer.go` and `deploy.go`. None of them
//! uses gas, and each sends its whole deposit back.

use alloc::{vec, vec::Vec};

use crate::{
    Context, Effects, Halt, Runtime, Status, caller,
    codec::{Address, Call, DeployerCall, Hash, owner_of},
    hash_leaf, key,
    key::path,
    settle::refund,
    sha3,
    state::Observed,
};

const IMMUTABLE: u8 = 0;
const OWNER_UPGRADEABLE: u8 = 1;

/// The target that names no contract.
pub(crate) fn address() -> Hash {
    sha3(&[b"ZENON_WASM_L2:deployer"])
}

impl Runtime {
    pub(crate) fn deployer(
        &mut self,
        state: &mut Observed,
        context: &Context,
        call: &Call,
        chunked: bool,
    ) -> Result<Effects, Halt> {
        let mut effects = self.operation(state, context, &call.payload, chunked)?;
        effects.outbox = refund(context.input_index, context.sender, call, call.amount, 0);
        Ok(effects)
    }

    /// Code comes in chunks only.
    fn operation(
        &mut self,
        state: &mut Observed,
        context: &Context,
        payload: &[u8],
        chunked: bool,
    ) -> Result<Effects, Halt> {
        let failed = Effects::of(Status::ValidationFailed);
        match DeployerCall::decode(payload) {
            Ok(DeployerCall::TransferOwnership { contract, owner }) => {
                transfer(state, context, contract, owner)
            }
            Ok(DeployerCall::Upgrade { contract, module }) if chunked => {
                self.upgrade(state, context, contract, module)
            }
            Ok(DeployerCall::Upgrade { contract, .. }) => Ok(Effects { contract, ..failed }),
            Ok(DeployerCall::Deploy { metadata, module }) if chunked => {
                let deployed = owner_of(metadata)
                    .ok()
                    .and_then(|owner| Some((owner, self.derive(module.to_vec())?)));
                Ok(match deployed {
                    Some((owner, code_hash)) => {
                        self.deploy(context, owner, sha3(&[module]), code_hash)
                    }
                    None => failed,
                })
            }
            _ => Ok(failed),
        }
    }

    fn deploy(
        &self,
        context: &Context,
        owner: Option<Address>,
        pre_code_hash: Hash,
        code_hash: Hash,
    ) -> Effects {
        let index = context.input_index.to_be_bytes();
        let contract = sha3(&[&context.sender, &index, &self.chain_id]);
        let policy = if owner.is_some() {
            OWNER_UPGRADEABLE
        } else {
            IMMUTABLE
        };
        let mut writes = vec![
            (key::CODE_HASH, Some(code_hash.to_vec())),
            (key::PRE_CODE_HASH, Some(pre_code_hash.to_vec())),
            (key::UPGRADE_POLICY, Some(vec![policy])),
        ];
        if let Some(owner) = owner {
            writes.push((key::OWNER, Some(caller(&owner).to_vec())));
        }
        success(
            contract,
            code_hash,
            writes,
            [pre_code_hash, code_hash].concat(),
        )
    }

    fn upgrade(
        &mut self,
        state: &mut Observed,
        context: &Context,
        contract: Hash,
        module: &[u8],
    ) -> Result<Effects, Halt> {
        // All four are read before anything is decided, so the witness does not
        // depend on who asks. The second one is read for that alone.
        let code_hash = state.read(&path(&contract, key::CODE_HASH))?;
        state.read(&path(&contract, key::PRE_CODE_HASH))?;
        let owned = owned_by(state, &contract, &context.sender)?;
        let Some(old) = hash_leaf(code_hash)? else {
            return Ok(failure(Status::ValidationFailed, contract, None));
        };
        if !owned {
            return Ok(failure(Status::Unauthorized, contract, Some(old)));
        }
        // An upgrade changes the CodeHash. Different sources can have the same.
        let Some(new) = self.derive(module.to_vec()).filter(|new| *new != old) else {
            return Ok(failure(Status::ValidationFailed, contract, Some(old)));
        };
        let writes = vec![
            (key::CODE_HASH, Some(new.to_vec())),
            (key::PRE_CODE_HASH, Some(sha3(&[module]).to_vec())),
        ];
        Ok(success(contract, new, writes, [old, new].concat()))
    }
}

/// Gives a contract another owner. The zero address leaves it without one, and
/// its code never changes again.
fn transfer(
    state: &mut Observed,
    context: &Context,
    contract: Hash,
    owner: Address,
) -> Result<Effects, Halt> {
    let code_hash = state.read(&path(&contract, key::CODE_HASH))?;
    let owned = owned_by(state, &contract, &context.sender)?;
    let Some(code_hash) = hash_leaf(code_hash)? else {
        return Ok(failure(Status::ValidationFailed, contract, None));
    };
    if !owned {
        return Ok(failure(Status::Unauthorized, contract, Some(code_hash)));
    }
    let writes = if owner == [0; 20] {
        vec![
            (key::UPGRADE_POLICY, Some(vec![IMMUTABLE])),
            (key::OWNER, None),
        ]
    } else {
        vec![(key::OWNER, Some(caller(&owner).to_vec()))]
    };
    Ok(success(contract, code_hash, writes, Vec::new()))
}

/// Reads the policy and the owner of a contract, always both.
fn owned_by(state: &mut Observed, contract: &Hash, sender: &Address) -> Result<bool, Halt> {
    let policy = state.read(&path(contract, key::UPGRADE_POLICY))?;
    let owner = state.read(&path(contract, key::OWNER))?;
    Ok(policy.is_some_and(|policy| policy == [OWNER_UPGRADEABLE])
        && owner.is_some_and(|owner| owner == caller(sender)))
}

fn failure(status: Status, contract: Hash, code_hash: Option<Hash>) -> Effects {
    Effects {
        contract,
        code_hash: code_hash.unwrap_or_default(),
        ..Effects::of(status)
    }
}

fn success(
    contract: Hash,
    code_hash: Hash,
    writes: Vec<(&[u8], Option<Vec<u8>>)>,
    return_data: Vec<u8>,
) -> Effects {
    let mut writes: Vec<_> = writes
        .into_iter()
        .map(|(local, value)| (path(&contract, local), value))
        .collect();
    writes.sort();
    Effects {
        contract,
        code_hash,
        writes,
        return_data,
        ..Effects::of(Status::Success)
    }
}
