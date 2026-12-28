//! Health maths and rescue planning: read-only, built from Blend's reserve data and the price feed.

use super::*;

/// (effective collateral, effective liabilities) in the feed's price scale.
pub(crate) fn effective_values(env: &Env, s: &Settings, owner: &Address) -> Result<(i128, i128), Error> {
    values_of(env, s, &load_pos(env, s, owner))
}

pub(crate) fn values_of(env: &Env, s: &Settings, positions: &Positions) -> Result<(i128, i128), Error> {
    let pool = PoolClient::new(env, &s.pool);
    let list = pool.get_reserve_list();

    let mut c_eff = 0i128;
    for (idx, b_tokens) in positions.collateral.iter() {
        let asset = list.get(idx).ok_or(Error::NoPrice)?;
        let r = pool.get_reserve(&asset);
        let price = price_of(env, &s.feed, &asset, s.max_price_age)?;
        let underlying = b_tokens * r.data.b_rate / SCALAR_12;
        let value = underlying * price / r.scalar;
        c_eff += value * r.config.c_factor as i128 / SCALAR_7;
    }
    let mut l_eff = 0i128;
    for (idx, d_tokens) in positions.liabilities.iter() {
        let asset = list.get(idx).ok_or(Error::NoPrice)?;
        let r = pool.get_reserve(&asset);
        let price = price_of(env, &s.feed, &asset, s.max_price_age)?;
        let underlying = d_tokens * r.data.d_rate / SCALAR_12;
        let value = underlying * price / r.scalar;
        l_eff += value * SCALAR_7 / r.config.l_factor as i128;
    }
    Ok((c_eff, l_eff))
}

/// Work out a rescue: how much to repay, from which funds, and the fee. Nothing is changed.
pub(crate) fn plan_rescue(env: &Env, s: &Settings, owner: &Address, st: &State, p: &Policy) -> Result<RescuePlan, Error> {
    let now = env.ledger().timestamp();
    let (c_eff, l_eff) = effective_values(env, s, owner)?;
    let hf_before = ratio(c_eff, l_eff);
    if hf_before >= s.trigger_hf {
        return Err(Error::PositionHealthy);
    }
    let spent = if st.window_start == 0 || now >= st.window_start + DAY {
        0
    } else {
        st.spent
    };
    let cap_left = s.daily_cap - spent;
    if cap_left <= 0 {
        return Err(Error::DailyCapReached);
    }
    // Effective liability that must go away so that c_eff / l_new == target.
    let l_target = c_eff * SCALAR_7 / s.target_hf;
    let l_cut = l_eff - l_target;
    if l_cut <= 0 {
        return Err(Error::NothingToRepay);
    }
    let pool = PoolClient::new(env, &s.pool);
    let reserve = pool.get_reserve(&s.debt_asset);
    let price = price_of(env, &s.feed, &s.debt_asset, s.max_price_age)?;
    // debt value to repay = l_cut * l_factor, converted into asset units
    let value = l_cut * reserve.config.l_factor as i128 / SCALAR_7;
    let mut want = value * reserve.scalar / price;
    let owed_pool = owed_debt(env, s, owner);
    if want > owed_pool {
        want = owed_pool;
    }
    if want > cap_left {
        want = cap_left;
    }
    // first line: the owner's buffer (the fee comes out of it too)
    let max_by_buffer = st.buffer * BPS / (BPS + s.fee_bps as i128);
    let from_buffer = if want < max_by_buffer { want } else { max_by_buffer };
    // second line: the guardian's own funds, up to the quoted limit still unused
    let room = (p.advance_cap - st.owed).max(0);
    let rest = want - from_buffer;
    let advance = if rest < room { rest } else { room };
    let total = from_buffer + advance;
    if total <= 0 {
        return Err(Error::NothingToRepay);
    }
    let fee = from_buffer * s.fee_bps as i128 / BPS;
    Ok(RescuePlan { hf_before, total, from_buffer, advance, fee })
}

/// Most a guardian could repay right now: what is left of the cap, and what the buffer
/// (after the fee) plus the unused advance limit cover.
pub(crate) fn rescue_capacity(env: &Env, s: &Settings, owner: &Address, st: &State, p: &Policy) -> i128 {
    let now = env.ledger().timestamp();
    let spent = if st.window_start == 0 || now >= st.window_start + DAY {
        0
    } else {
        st.spent
    };
    let cap_left = s.daily_cap - spent;
    let by_funds = st.buffer * BPS / (BPS + s.fee_bps as i128) + (p.advance_cap - st.owed).max(0);
    // nothing to rescue beyond what this owner still owes the pool
    let most = cap_left.min(by_funds);
    most.min(owed_debt(env, s, owner))
}

/// Debt currently owed to the pool in the debt asset, in asset units.
pub(crate) fn owed_debt(env: &Env, s: &Settings, owner: &Address) -> i128 {
    let pool = PoolClient::new(env, &s.pool);
    let positions = load_pos(env, s, owner);
    let list = pool.get_reserve_list();
    let reserve = pool.get_reserve(&s.debt_asset);
    let mut owed = 0i128;
    for (idx, d_tokens) in positions.liabilities.iter() {
        if list.get(idx) == Some(s.debt_asset.clone()) {
            // round up so a repayment never leaves a stroop of debt behind
            owed = (d_tokens * reserve.data.d_rate + SCALAR_12 - 1) / SCALAR_12;
        }
    }
    owed
}

pub(crate) fn ratio(c_eff: i128, l_eff: i128) -> i128 {
    if l_eff == 0 {
        i128::MAX
    } else {
        c_eff * SCALAR_7 / l_eff
    }
}

pub(crate) fn health_of(env: &Env, s: &Settings, owner: &Address) -> Result<i128, Error> {
    let (c, l) = effective_values(env, s, owner)?;
    Ok(ratio(c, l))
}

pub(crate) fn price_of(env: &Env, feed: &Address, asset: &Address, max_age: u64) -> Result<i128, Error> {
    let p = FeedClient::new(env, feed)
        .lastprice(&FeedAsset::Stellar(asset.clone()))
        .ok_or(Error::NoPrice)?;
    if p.price <= 0 {
        return Err(Error::NoPrice);
    }
    if p.timestamp + max_age < env.ledger().timestamp() {
        return Err(Error::StalePrice);
    }
    Ok(p.price)
}
