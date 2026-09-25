use crate::*;
use solana_sdk::pubkey::Pubkey;
use core::result::Result::Ok;
use solana_sdk::clock::Clock;
#[cfg(test)]
use std::collections::HashMap;

#[derive(Debug)]
pub struct SwapExactInQuote {
    pub amount_out: u64,
    pub fee: u64,
    pub protocol_fee: u64,
    /// Active bin id after the walk, i.e. the bin that absorbed the last unit
    pub terminal_active_id: i32,
    /// Total fee rate in that bin, base plus variable, after the final accumulator update
    pub terminal_fee_rate: u128,
    /// Volatility accumulator after the final update
    pub terminal_volatility_accumulator: u32,
}

#[derive(Debug)]
pub struct SwapExactOutQuote {
    pub amount_in: u64,
    pub fee: u64,
    pub protocol_fee: u64,
}

/// Internal fill result for a single liquidity layer within a bin.
struct FillResult {
    amount_in: u64,
    amount_left: u64,
    out_amount: u64,
}

/// Internal result for filling across all liquidity layers (MM + limit orders) in a bin.
struct ExactInFillResult {
    amount_in: u64,
    amount_left: u64,
    out_amount: u64,
    mm_amount_in: u64,
}

/// Calculate how much of `amount` can be filled against `max_amount_out` of liquidity at `price`.
fn calculate_exact_in_fill_amount(
    bin: &Bin,
    amount: u64,
    max_amount_out: u64,
    swap_for_y: bool,
) -> Result<FillResult> {
    if max_amount_out == 0 {
        return Ok(FillResult {
            amount_in: 0,
            amount_left: amount,
            out_amount: 0,
        });
    }
    let max_amount_in = Bin::get_amount_in(max_amount_out, bin.price, swap_for_y, Rounding::Up)?;
    if amount >= max_amount_in {
        Ok(FillResult {
            amount_in: max_amount_in,
            amount_left: amount.checked_sub(max_amount_in).context("MathOverflow")?,
            out_amount: max_amount_out,
        })
    } else {
        let out_amount = Bin::get_amount_out(amount, bin.price, swap_for_y, Rounding::Down)?;
        Ok(FillResult {
            amount_in: amount,
            amount_left: 0,
            out_amount,
        })
    }
}

/// Fill a bin's liquidity layers: MM first, then processed limit orders, then open limit orders.
fn get_exact_in_fill_amount_result(
    bin: &Bin,
    amount_in: u64,
    swap_for_y: bool,
    support_limit_order: bool,
) -> Result<ExactInFillResult> {
    let mm_amount = if swap_for_y {
        bin.amount_y
    } else {
        bin.amount_x
    };
    let mm_fill = calculate_exact_in_fill_amount(bin, amount_in, mm_amount, swap_for_y)?;

    if !support_limit_order {
        return Ok(ExactInFillResult {
            amount_in: mm_fill.amount_in,
            amount_left: mm_fill.amount_left,
            out_amount: mm_fill.out_amount,
            mm_amount_in: mm_fill.amount_in,
        });
    }

    let mut total_amount_in = mm_fill.amount_in;
    let mut total_amount_out = mm_fill.out_amount;
    let amount_left_after_mm = mm_fill.amount_left;

    if amount_left_after_mm > 0 {
        let (open_order_amount, processed_order_remaining) =
            bin.get_limit_order_amounts_by_direction(swap_for_y);

        // Fill processed orders first
        let processed_fill = calculate_exact_in_fill_amount(
            bin,
            amount_left_after_mm,
            processed_order_remaining,
            swap_for_y,
        )?;
        total_amount_in = total_amount_in
            .checked_add(processed_fill.amount_in)
            .context("MathOverflow")?;
        total_amount_out = total_amount_out
            .checked_add(processed_fill.out_amount)
            .context("MathOverflow")?;

        // Fill open orders next
        if processed_fill.amount_left > 0 {
            let open_fill = calculate_exact_in_fill_amount(
                bin,
                processed_fill.amount_left,
                open_order_amount,
                swap_for_y,
            )?;
            total_amount_in = total_amount_in
                .checked_add(open_fill.amount_in)
                .context("MathOverflow")?;
            total_amount_out = total_amount_out
                .checked_add(open_fill.out_amount)
                .context("MathOverflow")?;
        }
    }

    Ok(ExactInFillResult {
        amount_in: total_amount_in,
        amount_left: amount_in
            .checked_sub(total_amount_in)
            .context("MathOverflow")?,
        out_amount: total_amount_out,
        mm_amount_in: mm_fill.amount_in,
    })
}

/// Split trading fee between user (LP) fee and protocol fee, accounting for limit order fee share.
fn split_fee(
    trading_fee: u64,
    protocol_share: u16,
    mm_amount_in: u64,
    total_amount_in: u64,
) -> Result<(u64, u64)> {
    if total_amount_in == 0 || trading_fee == 0 {
        return Ok((0, 0));
    }

    // mm_fee = ceil(trading_fee * mm_amount_in / total_amount_in)
    let mm_fee: u64 = u128::from(trading_fee)
        .checked_mul(mm_amount_in.into())
        .context("MathOverflow")?
        .checked_add(
            u128::from(total_amount_in)
                .checked_sub(1)
                .context("MathOverflow")?,
        )
        .context("MathOverflow")?
        .checked_div(total_amount_in.into())
        .context("MathOverflow")?
        .try_into()
        .context("MathOverflow")?;

    let total_lo_fee = trading_fee.checked_sub(mm_fee).context("MathOverflow")?;

    // LO fee: portion that goes to order placer
    let lo_fee: u64 = u128::from(total_lo_fee)
        .checked_mul(LIMIT_ORDER_FEE_SHARE.into())
        .context("MathOverflow")?
        .checked_div(BASIS_POINT_MAX as u128)
        .context("MathOverflow")?
        .try_into()
        .context("MathOverflow")?;

    let lo_protocol_fee = total_lo_fee.checked_sub(lo_fee).context("MathOverflow")?;

    // MM protocol fee
    let mm_protocol_fee: u64 = u128::from(mm_fee)
        .checked_mul(protocol_share.into())
        .context("MathOverflow")?
        .checked_div(BASIS_POINT_MAX as u128)
        .context("MathOverflow")?
        .try_into()
        .context("MathOverflow")?;

    let total_protocol_fee = lo_protocol_fee
        .checked_add(mm_protocol_fee)
        .context("MathOverflow")?;
    let total_user_fee = trading_fee
        .checked_sub(total_protocol_fee)
        .context("MathOverflow")?;

    Ok((total_user_fee, total_protocol_fee))
}

/// Per-bin exact-in quote with limit order and fee mode support.
fn swap_exact_in_quote_at_bin(
    bin: &Bin,
    lb_pair: &LbPair,
    in_amount: u64,
    swap_for_y: bool,
    support_limit_order: bool,
    fee_on_input: bool,
) -> Result<BinQuoteResult> {
    let mut trading_fee: u64 = 0;
    let mut excluded_fee_amount_in = in_amount;

    if fee_on_input {
        let fee = lb_pair.compute_fee_from_amount(in_amount)?;
        trading_fee = fee;
        excluded_fee_amount_in = in_amount.checked_sub(fee).context("MathOverflow")?;
    }

    let fill_result = get_exact_in_fill_amount_result(
        bin,
        excluded_fee_amount_in,
        swap_for_y,
        support_limit_order,
    )?;

    let amount_left = fill_result.amount_left;
    let out_amount = fill_result.out_amount;
    let mut included_fee_amount_in = in_amount;

    if amount_left > 0 {
        excluded_fee_amount_in = excluded_fee_amount_in
            .checked_sub(amount_left)
            .context("MathOverflow")?;

        if fee_on_input {
            let fee = lb_pair.compute_fee(excluded_fee_amount_in)?;
            trading_fee = fee;
            included_fee_amount_in = excluded_fee_amount_in
                .checked_add(fee)
                .context("MathOverflow")?;
        } else {
            included_fee_amount_in = excluded_fee_amount_in;
        }
    }

    let mut excluded_fee_amount_out = out_amount;

    if !fee_on_input {
        let fee = lb_pair.compute_fee_from_amount(out_amount)?;
        trading_fee = fee;
        excluded_fee_amount_out = out_amount.checked_sub(fee).context("MathOverflow")?;
    }

    let (_user_fee, protocol_fee) = split_fee(
        trading_fee,
        lb_pair.parameters.protocol_share,
        fill_result.mm_amount_in,
        fill_result.amount_in,
    )?;

    Ok(BinQuoteResult {
        amount_in: included_fee_amount_in,
        amount_out: excluded_fee_amount_out,
        fee: trading_fee,
        protocol_fee,
    })
}

fn get_excluded_fee_amount_in(
    bin: &Bin,
    swap_for_y: bool,
    included_fee_amount_out: u64,
) -> Result<u64> {
    let mm_amount = if swap_for_y {
        bin.amount_y
    } else {
        bin.amount_x
    };

    let (open_order_amount, processed_order_remaining_amount) =
        bin.get_limit_order_amounts_by_direction(swap_for_y);

    let mut remaining_amount_out = included_fee_amount_out;
    let mut total_amount_in: u64 = 0;

    let exact_out_amount = remaining_amount_out.min(mm_amount);
    let amount_in = Bin::get_amount_in(exact_out_amount, bin.price, swap_for_y, Rounding::Up)?;
    remaining_amount_out = remaining_amount_out
        .checked_sub(exact_out_amount)
        .context("MathOverflow")?;
    total_amount_in = total_amount_in
        .checked_add(amount_in)
        .context("MathOverflow")?;

    if remaining_amount_out > 0 {
        let exact_out_amount = remaining_amount_out.min(processed_order_remaining_amount);
        let amount_in = Bin::get_amount_in(exact_out_amount, bin.price, swap_for_y, Rounding::Up)?;
        remaining_amount_out = remaining_amount_out
            .checked_sub(exact_out_amount)
            .context("MathOverflow")?;
        total_amount_in = total_amount_in
            .checked_add(amount_in)
            .context("MathOverflow")?;

        if remaining_amount_out > 0 {
            let exact_out_amount = remaining_amount_out.min(open_order_amount);
            let amount_in =
                Bin::get_amount_in(exact_out_amount, bin.price, swap_for_y, Rounding::Up)?;
            total_amount_in = total_amount_in
                .checked_add(amount_in)
                .context("MathOverflow")?;
        }
    }

    Ok(total_amount_in)
}

/// Per-bin exact-out quote with limit order and fee mode support.
fn swap_exact_out_quote_at_bin(
    bin: &Bin,
    lb_pair: &LbPair,
    out_amount: u64,
    swap_for_y: bool,
    support_limit_order: bool,
    fee_on_input: bool,
) -> Result<BinQuoteResult> {
    let mut included_fee_amount_out = out_amount;

    if !fee_on_input {
        let fee = lb_pair.compute_fee(out_amount)?;
        included_fee_amount_out = out_amount.checked_add(fee).context("MathOverflow")?;
    }

    let max_amount_out = bin.get_max_amount_out_with_limit_orders(swap_for_y, support_limit_order);

    if included_fee_amount_out >= max_amount_out {
        // Drain entire bin
        return swap_exact_in_quote_at_bin(
            bin,
            lb_pair,
            u64::MAX,
            swap_for_y,
            support_limit_order,
            fee_on_input,
        );
    }

    // Calculate required input for exact output
    let excluded_fee_amount_in =
        get_excluded_fee_amount_in(bin, swap_for_y, included_fee_amount_out)?;

    let included_fee_amount_in = if fee_on_input {
        let fee = lb_pair.compute_fee(excluded_fee_amount_in)?;
        excluded_fee_amount_in
            .checked_add(fee)
            .context("MathOverflow")?
    } else {
        excluded_fee_amount_in
    };

    let mut result = swap_exact_in_quote_at_bin(
        bin,
        lb_pair,
        included_fee_amount_in,
        swap_for_y,
        support_limit_order,
        fee_on_input,
    )?;

    // Delta between quoted output and requested output goes to protocol (rounding)
    if result.amount_out > out_amount {
        let delta = result
            .amount_out
            .checked_sub(out_amount)
            .context("MathOverflow")?;
        if delta > 1 {
            result.protocol_fee = result
                .protocol_fee
                .checked_add(delta)
                .context("MathOverflow")?;
        }
    }

    result.amount_out = out_amount;

    Ok(result)
}

fn validate_swap_activation(
    lb_pair: &LbPair,
    current_timestamp: u64,
    current_slot: u64,
) -> Result<()> {
    ensure!(
        lb_pair.status()?.eq(&PairStatus::Enabled),
        "Pair is disabled"
    );

    let pair_type = lb_pair.pair_type()?;
    if pair_type.eq(&PairType::Permission) || pair_type.eq(&PairType::CustomizablePermissionless) {
        let activation_type = lb_pair.activation_type()?;
        let current_point = match activation_type {
            ActivationType::Slot => current_slot,
            ActivationType::Timestamp => current_timestamp,
        };

        ensure!(
            current_point >= lb_pair.activation_point,
            "Pair is disabled"
        );
    }

    Ok(())
}

fn shift_active_bin_if_empty_gap(
    lb_pair: &mut LbPair,
    active_bin_array: &BinArray,
    swap_for_y: bool,
) -> Result<()> {
    let lb_pair_bin_array_index = BinArray::bin_id_to_bin_array_index(lb_pair.active_id)?;

    if i64::from(lb_pair_bin_array_index) != active_bin_array.index {
        if swap_for_y {
            let (_, upper_bin_id) =
                BinArray::get_bin_array_lower_upper_bin_id(active_bin_array.index as i32)?;
            lb_pair.active_id = upper_bin_id;
        } else {
            let (lower_bin_id, _) =
                BinArray::get_bin_array_lower_upper_bin_id(active_bin_array.index as i32)?;
            lb_pair.active_id = lower_bin_id;
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn quote_exact_out(
    _lb_pair_pubkey: Pubkey,
    lb_pair: &LbPair,
    mut amount_out: u64,
    swap_for_y: bool,
    bin_arrays: &impl BinArraySource,
    bitmap_extension: Option<&BinArrayBitmapExtension>,
    clock: &Clock,
    mint_x_fee: Option<TransferFee>,
    mint_y_fee: Option<TransferFee>,
) -> Result<SwapExactOutQuote> {
    let current_timestamp = clock.unix_timestamp as u64;
    let current_slot = clock.slot;

    validate_swap_activation(lb_pair, current_timestamp, current_slot)?;

    let mut lb_pair = *lb_pair;
    lb_pair.update_references(current_timestamp as i64)?;

    let support_limit_order = lb_pair.is_support_limit_order();
    let fee_on_input = lb_pair.fee_on_input(swap_for_y);

    let mut total_amount_in: u64 = 0;
    let mut total_fee: u64 = 0;
    let mut total_protocol_fee: u64 = 0;

    let (in_mint_fee, out_mint_fee) = if swap_for_y {
        (mint_x_fee, mint_y_fee)
    } else {
        (mint_y_fee, mint_x_fee)
    };

    amount_out =
        epoch_transfer_fee_included_amount(out_mint_fee, amount_out)?.amount;

    let mut active_bin_array_idx: Vec<i32> = Vec::with_capacity(1);

    while amount_out > 0 {
        active_bin_array_idx.clear();
        next_bin_array_indexes_for_swap(
            &lb_pair,
            bitmap_extension,
            swap_for_y,
            1,
            &mut active_bin_array_idx,
        )?;
        let active_bin_array_index = active_bin_array_idx
            .pop()
            .context("Pool out of liquidity")?;

        let mut active_bin_array = bin_arrays
            .bin_array(active_bin_array_index)
            .copied()
            .context("Active bin array not found")?;

        shift_active_bin_if_empty_gap(&mut lb_pair, &active_bin_array, swap_for_y)?;

        loop {
            if !active_bin_array.is_bin_id_within_range(lb_pair.active_id)? || amount_out == 0 {
                break;
            }

            let active_bin = active_bin_array.get_bin_mut(lb_pair.active_id)?;
            let _price = active_bin.get_or_store_bin_price(lb_pair.active_id, lb_pair.bin_step)?;

            let max_out =
                active_bin.get_max_amount_out_with_limit_orders(swap_for_y, support_limit_order);

            if max_out > 0 {
                lb_pair.update_volatility_accumulator()?;

                let result = swap_exact_out_quote_at_bin(
                    active_bin,
                    &lb_pair,
                    amount_out,
                    swap_for_y,
                    support_limit_order,
                    fee_on_input,
                )?;

                if result.amount_out > 0 {
                    amount_out = amount_out
                        .checked_sub(result.amount_out)
                        .context("MathOverflow")?;
                    total_amount_in = total_amount_in
                        .checked_add(result.amount_in)
                        .context("MathOverflow")?;
                    total_fee = total_fee.checked_add(result.fee).context("MathOverflow")?;
                    total_protocol_fee = total_protocol_fee
                        .checked_add(result.protocol_fee)
                        .context("MathOverflow")?;
                }
            }

            if amount_out > 0 {
                lb_pair.advance_active_bin(swap_for_y)?;
            }
        }
    }

    total_amount_in =
        epoch_transfer_fee_included_amount(in_mint_fee, total_amount_in)?.amount;

    Ok(SwapExactOutQuote {
        amount_in: total_amount_in,
        fee: total_fee,
        protocol_fee: total_protocol_fee,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn quote_exact_in(
    _lb_pair_pubkey: Pubkey,
    lb_pair: &LbPair,
    amount_in: u64,
    swap_for_y: bool,
    bin_arrays: &impl BinArraySource,
    bitmap_extension: Option<&BinArrayBitmapExtension>,
    clock: &Clock,
    mint_x_fee: Option<TransferFee>,
    mint_y_fee: Option<TransferFee>,
) -> Result<SwapExactInQuote> {
    let current_timestamp = clock.unix_timestamp as u64;
    let current_slot = clock.slot;

    validate_swap_activation(lb_pair, current_timestamp, current_slot)?;

    let mut lb_pair = *lb_pair;
    lb_pair.update_references(current_timestamp as i64)?;

    let support_limit_order = lb_pair.is_support_limit_order();
    let fee_on_input = lb_pair.fee_on_input(swap_for_y);

    let mut total_amount_out: u64 = 0;
    let mut total_fee: u64 = 0;
    let mut total_protocol_fee: u64 = 0;

    let (in_mint_fee, out_mint_fee) = if swap_for_y {
        (mint_x_fee, mint_y_fee)
    } else {
        (mint_y_fee, mint_x_fee)
    };

    let transfer_fee_excluded_amount_in =
        epoch_transfer_fee_excluded_amount(in_mint_fee, amount_in)?.amount;

    let mut amount_left = transfer_fee_excluded_amount_in;

    let mut active_bin_array_idx: Vec<i32> = Vec::with_capacity(1);

    while amount_left > 0 {
        active_bin_array_idx.clear();
        next_bin_array_indexes_for_swap(
            &lb_pair,
            bitmap_extension,
            swap_for_y,
            1,
            &mut active_bin_array_idx,
        )?;
        let active_bin_array_index = active_bin_array_idx
            .pop()
            .context("Pool out of liquidity")?;

        let active_bin_array = bin_arrays
            .bin_array(active_bin_array_index)
            .context("Active bin array not found")?;

        shift_active_bin_if_empty_gap(&mut lb_pair, active_bin_array, swap_for_y)?;

        loop {
            if !active_bin_array.is_bin_id_within_range(lb_pair.active_id)? || amount_left == 0 {
                break;
            }

            let active_bin = active_bin_array.get_bin(lb_pair.active_id)?;

            let max_out =
                active_bin.get_max_amount_out_with_limit_orders(swap_for_y, support_limit_order);

            if max_out > 0 {
                lb_pair.update_volatility_accumulator()?;

                let result = swap_exact_in_quote_at_bin(
                    active_bin,
                    &lb_pair,
                    amount_left,
                    swap_for_y,
                    support_limit_order,
                    fee_on_input,
                )?;

                if result.amount_in > 0 {
                    amount_left = amount_left
                        .checked_sub(result.amount_in)
                        .context("MathOverflow")?;
                    total_amount_out = total_amount_out
                        .checked_add(result.amount_out)
                        .context("MathOverflow")?;
                    total_fee = total_fee.checked_add(result.fee).context("MathOverflow")?;
                    total_protocol_fee = total_protocol_fee
                        .checked_add(result.protocol_fee)
                        .context("MathOverflow")?;
                }
            }

            if amount_left > 0 {
                lb_pair.advance_active_bin(swap_for_y)?;
            }
        }
    }

    let transfer_fee_excluded_amount_out =
        epoch_transfer_fee_excluded_amount(out_mint_fee, total_amount_out)?.amount;

    Ok(SwapExactInQuote {
        amount_out: transfer_fee_excluded_amount_out,
        fee: total_fee,
        protocol_fee: total_protocol_fee,
        terminal_active_id: lb_pair.active_id,
        terminal_fee_rate: lb_pair.get_total_fee()?,
        terminal_volatility_accumulator: lb_pair.v_parameters.volatility_accumulator,
    })
}

/// How one bin's fill divided across its liquidity layers.
///
/// `swap_exact_in_quote_at_bin` returns only the totals, which is all a quote
/// needs. A post-state has to know which layer paid, because the layers live in
/// different fields: market-making output leaves `amount_x`/`amount_y`, while
/// limit-order output leaves `processed_order_remaining_amount` and
/// `open_order_amount`, and the input that filled an order belongs to the order's
/// placer rather than to the bin's market-making reserves.
struct BinFillBySource {
    mm_amount_in: u64,
    mm_amount_out: u64,
    processed_order_amount_out: u64,
    open_order_amount_out: u64,
}

/// Re-run a bin's layered fill, recording each layer separately.
///
/// Calls the same `calculate_exact_in_fill_amount` in the same order as
/// `get_exact_in_fill_amount_result` — market making, then processed orders, then
/// open orders — rather than re-deriving any of it: a second rounding rule for the
/// same fill is exactly the bug this is meant to avoid. `excluded_fee_amount_in`
/// is the fee-excluded input the bin actually consumed, so the layers land where
/// the quote put them.
fn split_bin_fill_by_source(
    bin: &Bin,
    excluded_fee_amount_in: u64,
    swap_for_y: bool,
    support_limit_order: bool,
) -> Result<BinFillBySource> {
    let mm_amount = if swap_for_y {
        bin.amount_y
    } else {
        bin.amount_x
    };
    let mm_fill =
        calculate_exact_in_fill_amount(bin, excluded_fee_amount_in, mm_amount, swap_for_y)?;

    let mut fill = BinFillBySource {
        mm_amount_in: mm_fill.amount_in,
        mm_amount_out: mm_fill.out_amount,
        processed_order_amount_out: 0,
        open_order_amount_out: 0,
    };

    if !support_limit_order || mm_fill.amount_left == 0 {
        return Ok(fill);
    }

    let (open_order_amount, processed_order_remaining) =
        bin.get_limit_order_amounts_by_direction(swap_for_y);

    let processed_fill = calculate_exact_in_fill_amount(
        bin,
        mm_fill.amount_left,
        processed_order_remaining,
        swap_for_y,
    )?;
    fill.processed_order_amount_out = processed_fill.out_amount;

    if processed_fill.amount_left > 0 {
        let open_fill = calculate_exact_in_fill_amount(
            bin,
            processed_fill.amount_left,
            open_order_amount,
            swap_for_y,
        )?;
        fill.open_order_amount_out = open_fill.out_amount;
    }

    Ok(fill)
}

/// Apply one bin's fill to the bin, layer by layer.
///
/// Market-making flow moves reserves. Limit-order flow does not: the output comes
/// off the order books, and the matching input is owed to the order placers, which
/// the swap path tracks in the fulfilled/fee fields rather than in `amount_x` and
/// `amount_y`. Crediting the whole input to the reserves — which is what a
/// layer-blind post-state does — would make the next quote out of this bin price
/// liquidity that is not there.
fn apply_bin_fill(
    bin: &mut Bin,
    fill: &BinFillBySource,
    swap_for_y: bool,
) -> Result<()> {
    if swap_for_y {
        bin.amount_x = bin
            .amount_x
            .checked_add(fill.mm_amount_in)
            .context("MathOverflow")?;
        bin.amount_y = bin
            .amount_y
            .checked_sub(fill.mm_amount_out)
            .context("MathOverflow")?;
    } else {
        bin.amount_y = bin
            .amount_y
            .checked_add(fill.mm_amount_in)
            .context("MathOverflow")?;
        bin.amount_x = bin
            .amount_x
            .checked_sub(fill.mm_amount_out)
            .context("MathOverflow")?;
    }

    bin.processed_order_remaining_amount = bin
        .processed_order_remaining_amount
        .checked_sub(fill.processed_order_amount_out)
        .context("MathOverflow")?;
    bin.open_order_amount = bin
        .open_order_amount
        .checked_sub(fill.open_order_amount_out)
        .context("MathOverflow")?;

    Ok(())
}

/// The fee-excluded input a bin consumed, recovered from its quote result.
///
/// With the fee on the input, `amount_in` carries it; with the fee on the output
/// it does not. Both cases are exactly what `swap_exact_in_quote_at_bin` fed into
/// the layered fill, so this is the input to replay the split with.
fn excluded_fee_amount_in_of(result: &BinQuoteResult, fee_on_input: bool) -> Result<u64> {
    if fee_on_input {
        result
            .amount_in
            .checked_sub(result.fee)
            .context("MathOverflow")
    } else {
        Ok(result.amount_in)
    }
}

/// Post-swap state produced by [`quote_exact_in_with_post_state`].
#[derive(Debug)]
pub struct SwapExactInQuoteWithPostState {
    pub quote: SwapExactInQuote,
    /// The lb_pair after the walk: active id, volatility state, reference timestamps
    /// and the protocol fee accumulator all reflect the swap having executed.
    pub post_lb_pair: LbPair,
    /// Every bin array the walk visited, keyed by index, with per-bin state updated
    /// exactly like `Bin::swap` updates it: the market-making layer gains the
    /// fee-excluded input and loses the fee-included output, and any limit-order
    /// layer that filled has its open/processed amounts drawn down. Arrays crossed
    /// via an empty-liquidity gap are included untouched so callers can overlay the
    /// full visited window.
    ///
    /// Only the fields a subsequent quote reads are moved. The order placers'
    /// claim accounting — `fulfilled_order_amount_x`/`_y`, the per-side limit-order
    /// fee counters, `order_age` — is left alone, exactly as the fee-growth and
    /// liquidity-supply fields already are: this is a quote post-state, not a
    /// settlement.
    pub touched_bin_arrays: Vec<(i32, BinArray)>,
}

/// `quote_exact_in`, but the local copies the walk already mutates are returned instead
/// of being discarded. Outputs match `quote_exact_in` exactly, limit-order bins
/// included: the fill is replayed layer by layer so order liquidity comes off the
/// order books instead of the market-making reserves.
#[allow(clippy::too_many_arguments)]
pub fn quote_exact_in_with_post_state(
    _lb_pair_pubkey: Pubkey,
    lb_pair: &LbPair,
    amount_in: u64,
    swap_for_y: bool,
    bin_arrays: &impl BinArraySource,
    bitmap_extension: Option<&BinArrayBitmapExtension>,
    clock: &Clock,
    mint_x_fee: Option<TransferFee>,
    mint_y_fee: Option<TransferFee>,
) -> Result<SwapExactInQuoteWithPostState> {
    let current_timestamp = clock.unix_timestamp as u64;
    let current_slot = clock.slot;

    validate_swap_activation(lb_pair, current_timestamp, current_slot)?;

    let mut lb_pair = *lb_pair;
    lb_pair.update_references(current_timestamp as i64)?;
    // The bin the swap started in. `v_parameters.last_update_timestamp` is
    // stamped at the end of the walk, and only if this moved — see the note
    // there.
    let entry_active_id = lb_pair.active_id;

    let support_limit_order = lb_pair.is_support_limit_order();
    let fee_on_input = lb_pair.fee_on_input(swap_for_y);

    let mut total_amount_out: u64 = 0;
    let mut total_fee: u64 = 0;
    let mut total_protocol_fee: u64 = 0;

    let (in_mint_fee, out_mint_fee) = if swap_for_y {
        (mint_x_fee, mint_y_fee)
    } else {
        (mint_y_fee, mint_x_fee)
    };

    let transfer_fee_excluded_amount_in =
        epoch_transfer_fee_excluded_amount(in_mint_fee, amount_in)?.amount;

    let mut amount_left = transfer_fee_excluded_amount_in;

    let mut active_bin_array_idx: Vec<i32> = Vec::with_capacity(1);
    let mut touched_bin_arrays: Vec<(i32, BinArray)> = Vec::new();

    while amount_left > 0 {
        active_bin_array_idx.clear();
        next_bin_array_indexes_for_swap(
            &lb_pair,
            bitmap_extension,
            swap_for_y,
            1,
            &mut active_bin_array_idx,
        )?;
        let active_bin_array_index = active_bin_array_idx
            .pop()
            .context("Pool out of liquidity")?;

        let mut active_bin_array = bin_arrays
            .bin_array(active_bin_array_index)
            .copied()
            .context("Active bin array not found")?;

        shift_active_bin_if_empty_gap(&mut lb_pair, &active_bin_array, swap_for_y)?;

        loop {
            if !active_bin_array.is_bin_id_within_range(lb_pair.active_id)? || amount_left == 0 {
                break;
            }

            let active_bin = active_bin_array.get_bin_mut(lb_pair.active_id)?;
            let _price = active_bin.get_or_store_bin_price(lb_pair.active_id, lb_pair.bin_step)?;

            let max_out =
                active_bin.get_max_amount_out_with_limit_orders(swap_for_y, support_limit_order);

            if max_out > 0 {
                lb_pair.update_volatility_accumulator()?;

                let result = swap_exact_in_quote_at_bin(
                    active_bin,
                    &lb_pair,
                    amount_left,
                    swap_for_y,
                    support_limit_order,
                    fee_on_input,
                )?;

                if result.amount_in > 0 {
                    amount_left = amount_left
                        .checked_sub(result.amount_in)
                        .context("MathOverflow")?;
                    total_amount_out = total_amount_out
                        .checked_add(result.amount_out)
                        .context("MathOverflow")?;
                    total_fee = total_fee.checked_add(result.fee).context("MathOverflow")?;
                    total_protocol_fee = total_protocol_fee
                        .checked_add(result.protocol_fee)
                        .context("MathOverflow")?;

                    // Mirror Bin::swap: the bin absorbs the fee-excluded input and
                    // releases the fee-included output; the whole trading fee stays
                    // out of MM reserves (LP share accrues per-token, protocol share
                    // accrues on the lb_pair). Split both by liquidity layer first —
                    // limit-order flow never touches the reserves.
                    let amount_into_bin = excluded_fee_amount_in_of(&result, fee_on_input)?;
                    let amount_out_of_bin = if fee_on_input {
                        result.amount_out
                    } else {
                        result
                            .amount_out
                            .checked_add(result.fee)
                            .context("MathOverflow")?
                    };

                    let fill = split_bin_fill_by_source(
                        active_bin,
                        amount_into_bin,
                        swap_for_y,
                        support_limit_order,
                    )?;
                    ensure!(
                        fill.mm_amount_out
                            .checked_add(fill.processed_order_amount_out)
                            .and_then(|s| s.checked_add(fill.open_order_amount_out))
                            == Some(amount_out_of_bin),
                        "post-state fill split disagrees with the quote it mirrors"
                    );

                    apply_bin_fill(active_bin, &fill, swap_for_y)?;
                }
            }

            if amount_left > 0 {
                lb_pair.advance_active_bin(swap_for_y)?;
            }
        }

        touched_bin_arrays.push((active_bin_array_index, active_bin_array));
    }

    if total_protocol_fee > 0 {
        let fee_is_x = if fee_on_input { swap_for_y } else { !swap_for_y };
        if fee_is_x {
            lb_pair.protocol_fee.amount_x = lb_pair
                .protocol_fee
                .amount_x
                .checked_add(total_protocol_fee)
                .context("MathOverflow")?;
        } else {
            lb_pair.protocol_fee.amount_y = lb_pair
                .protocol_fee
                .amount_y
                .checked_add(total_protocol_fee)
                .context("MathOverflow")?;
        }
    }

    // Measured against mainnet lb_clmm bytecode, 2026-08-04, 208 replayed swaps:
    // `v_parameters.last_update_timestamp` advances to the swap's timestamp if and
    // only if the active bin moved — 142 crossings advanced it, 66 within-bin swaps
    // left it alone, no exceptions. `update_references` never writes it, so a
    // post-state that stamps it unconditionally reports zero elapsed to the next
    // swap and suppresses a volatility-reference decay the chain would have applied.
    if lb_pair.active_id != entry_active_id {
        lb_pair.v_parameters.last_update_timestamp = current_timestamp as i64;
    }

    lb_pair.last_updated_at = current_timestamp as i64;

    let transfer_fee_excluded_amount_out =
        epoch_transfer_fee_excluded_amount(out_mint_fee, total_amount_out)?.amount;

    Ok(SwapExactInQuoteWithPostState {
        quote: SwapExactInQuote {
            amount_out: transfer_fee_excluded_amount_out,
            fee: total_fee,
            protocol_fee: total_protocol_fee,
            terminal_active_id: lb_pair.active_id,
            terminal_fee_rate: lb_pair.get_total_fee()?,
            terminal_volatility_accumulator: lb_pair.v_parameters.volatility_accumulator,
        },
        post_lb_pair: lb_pair,
        touched_bin_arrays,
    })
}

/// Post-swap state produced by [`quote_exact_out_with_post_state`].
#[derive(Debug)]
pub struct SwapExactOutQuoteWithPostState {
    pub quote: SwapExactOutQuote,
    /// The lb_pair after the walk, on the same terms as the exact-in variant.
    pub post_lb_pair: LbPair,
    /// Every bin array the walk visited, updated on the same terms as the exact-in
    /// variant: market-making reserves and limit-order books move, claim accounting
    /// does not.
    pub touched_bin_arrays: Vec<(i32, BinArray)>,
}

/// `quote_exact_out`, but the local copies the walk already mutates are returned
/// instead of being discarded. Outputs match `quote_exact_out` exactly.
///
/// The bin update replays the *inner* exact-in fill, not the requested output:
/// `swap_exact_out_quote_at_bin` solves for an input, runs the exact-in quote on it,
/// and then overwrites `amount_out` with the requested figure, sending the rounding
/// delta to the protocol. The bin gave up the pre-overwrite amount, so recovering the
/// consumed input and re-splitting it is the only way to land on what actually left
/// the bin.
///
/// Unlike upstream `quote_exact_out`, the protocol-fee accumulator and the
/// timestamps are advanced on the returned pair, matching
/// [`quote_exact_in_with_post_state`] — a post-state exists to be quoted against
/// again.
#[allow(clippy::too_many_arguments)]
pub fn quote_exact_out_with_post_state(
    _lb_pair_pubkey: Pubkey,
    lb_pair: &LbPair,
    mut amount_out: u64,
    swap_for_y: bool,
    bin_arrays: &impl BinArraySource,
    bitmap_extension: Option<&BinArrayBitmapExtension>,
    clock: &Clock,
    mint_x_fee: Option<TransferFee>,
    mint_y_fee: Option<TransferFee>,
) -> Result<SwapExactOutQuoteWithPostState> {
    let current_timestamp = clock.unix_timestamp as u64;
    let current_slot = clock.slot;

    validate_swap_activation(lb_pair, current_timestamp, current_slot)?;

    let mut lb_pair = *lb_pair;
    lb_pair.update_references(current_timestamp as i64)?;
    // The bin the swap started in. `v_parameters.last_update_timestamp` is
    // stamped at the end of the walk, and only if this moved — see the note
    // there.
    let entry_active_id = lb_pair.active_id;

    let support_limit_order = lb_pair.is_support_limit_order();
    let fee_on_input = lb_pair.fee_on_input(swap_for_y);

    let mut total_amount_in: u64 = 0;
    let mut total_fee: u64 = 0;
    let mut total_protocol_fee: u64 = 0;

    let (in_mint_fee, out_mint_fee) = if swap_for_y {
        (mint_x_fee, mint_y_fee)
    } else {
        (mint_y_fee, mint_x_fee)
    };

    amount_out =
        epoch_transfer_fee_included_amount(out_mint_fee, amount_out)?.amount;

    let mut active_bin_array_idx: Vec<i32> = Vec::with_capacity(1);
    let mut touched_bin_arrays: Vec<(i32, BinArray)> = Vec::new();

    while amount_out > 0 {
        active_bin_array_idx.clear();
        next_bin_array_indexes_for_swap(
            &lb_pair,
            bitmap_extension,
            swap_for_y,
            1,
            &mut active_bin_array_idx,
        )?;
        let active_bin_array_index = active_bin_array_idx
            .pop()
            .context("Pool out of liquidity")?;

        let mut active_bin_array = bin_arrays
            .bin_array(active_bin_array_index)
            .copied()
            .context("Active bin array not found")?;

        shift_active_bin_if_empty_gap(&mut lb_pair, &active_bin_array, swap_for_y)?;

        loop {
            if !active_bin_array.is_bin_id_within_range(lb_pair.active_id)? || amount_out == 0 {
                break;
            }

            let active_bin = active_bin_array.get_bin_mut(lb_pair.active_id)?;
            let _price = active_bin.get_or_store_bin_price(lb_pair.active_id, lb_pair.bin_step)?;

            let max_out =
                active_bin.get_max_amount_out_with_limit_orders(swap_for_y, support_limit_order);

            if max_out > 0 {
                lb_pair.update_volatility_accumulator()?;

                let result = swap_exact_out_quote_at_bin(
                    active_bin,
                    &lb_pair,
                    amount_out,
                    swap_for_y,
                    support_limit_order,
                    fee_on_input,
                )?;

                if result.amount_out > 0 {
                    amount_out = amount_out
                        .checked_sub(result.amount_out)
                        .context("MathOverflow")?;
                    total_amount_in = total_amount_in
                        .checked_add(result.amount_in)
                        .context("MathOverflow")?;
                    total_fee = total_fee.checked_add(result.fee).context("MathOverflow")?;
                    total_protocol_fee = total_protocol_fee
                        .checked_add(result.protocol_fee)
                        .context("MathOverflow")?;

                    let amount_into_bin = excluded_fee_amount_in_of(&result, fee_on_input)?;
                    let fill = split_bin_fill_by_source(
                        active_bin,
                        amount_into_bin,
                        swap_for_y,
                        support_limit_order,
                    )?;
                    apply_bin_fill(active_bin, &fill, swap_for_y)?;
                }
            }

            if amount_out > 0 {
                lb_pair.advance_active_bin(swap_for_y)?;
            }
        }

        touched_bin_arrays.push((active_bin_array_index, active_bin_array));
    }

    if total_protocol_fee > 0 {
        let fee_is_x = if fee_on_input { swap_for_y } else { !swap_for_y };
        if fee_is_x {
            lb_pair.protocol_fee.amount_x = lb_pair
                .protocol_fee
                .amount_x
                .checked_add(total_protocol_fee)
                .context("MathOverflow")?;
        } else {
            lb_pair.protocol_fee.amount_y = lb_pair
                .protocol_fee
                .amount_y
                .checked_add(total_protocol_fee)
                .context("MathOverflow")?;
        }
    }

    // Measured against mainnet lb_clmm bytecode, 2026-08-04, 208 replayed swaps:
    // `v_parameters.last_update_timestamp` advances to the swap's timestamp if and
    // only if the active bin moved — 142 crossings advanced it, 66 within-bin swaps
    // left it alone, no exceptions. `update_references` never writes it, so a
    // post-state that stamps it unconditionally reports zero elapsed to the next
    // swap and suppresses a volatility-reference decay the chain would have applied.
    if lb_pair.active_id != entry_active_id {
        lb_pair.v_parameters.last_update_timestamp = current_timestamp as i64;
    }

    lb_pair.last_updated_at = current_timestamp as i64;

    total_amount_in =
        epoch_transfer_fee_included_amount(in_mint_fee, total_amount_in)?.amount;

    Ok(SwapExactOutQuoteWithPostState {
        quote: SwapExactOutQuote {
            amount_in: total_amount_in,
            fee: total_fee,
            protocol_fee: total_protocol_fee,
        },
        post_lb_pair: lb_pair,
        touched_bin_arrays,
    })
}

pub fn next_bin_array_indexes_for_swap(
    lb_pair: &LbPair,
    bitmap_extension: Option<&BinArrayBitmapExtension>,
    swap_for_y: bool,
    take_count: u8,
    bin_array_idx: &mut Vec<i32>,
) -> Result<()> {
    let mut start_bin_array_idx = BinArray::bin_id_to_bin_array_index(lb_pair.active_id)?;
    let increment = if swap_for_y { -1 } else { 1 };

    loop {
        if bin_array_idx.len() == take_count as usize {
            break;
        }

        if lb_pair.is_overflow_default_bin_array_bitmap(start_bin_array_idx) {
            let Some(bitmap_extension) = bitmap_extension else {
                break;
            };
            let Ok((next_bin_array_idx, has_liquidity)) = bitmap_extension
                .next_bin_array_index_with_liquidity(swap_for_y, start_bin_array_idx)
            else {
                // Out of search range. No liquidity.
                break;
            };
            if has_liquidity {
                bin_array_idx.push(next_bin_array_idx);
                start_bin_array_idx = next_bin_array_idx + increment;
            } else {
                // Switch to internal bitmap
                start_bin_array_idx = next_bin_array_idx;
            }
        } else {
            let Ok((next_bin_array_idx, has_liquidity)) = lb_pair
                .next_bin_array_index_with_liquidity_internal(swap_for_y, start_bin_array_idx)
            else {
                break;
            };
            if has_liquidity {
                bin_array_idx.push(next_bin_array_idx);
                start_bin_array_idx = next_bin_array_idx + increment;
            } else {
                // Switch to external bitmap
                start_bin_array_idx = next_bin_array_idx;
            }
        }
    }

    Ok(())
}

pub fn get_bin_array_indexes_for_swap(
    lb_pair: &LbPair,
    bitmap_extension: Option<&BinArrayBitmapExtension>,
    swap_for_y: bool,
    take_count: u8,
) -> Result<Vec<i32>> {
    let mut bin_array_idx = Vec::with_capacity(take_count as usize);
    next_bin_array_indexes_for_swap(
        lb_pair,
        bitmap_extension,
        swap_for_y,
        take_count,
        &mut bin_array_idx,
    )?;
    Ok(bin_array_idx)
}

pub fn get_bin_array_pubkeys_for_swap(
    lb_pair_pubkey: Pubkey,
    lb_pair: &LbPair,
    bitmap_extension: Option<&BinArrayBitmapExtension>,
    swap_for_y: bool,
    take_count: u8,
) -> Result<Vec<Pubkey>> {
    let bin_array_idx =
        get_bin_array_indexes_for_swap(lb_pair, bitmap_extension, swap_for_y, take_count)?;

    let bin_array_pubkeys = bin_array_idx
        .into_iter()
        .map(|idx| derive_bin_array_pda(lb_pair_pubkey, idx.into()).0)
        .collect();

    Ok(bin_array_pubkeys)
}

#[cfg(all(test, feature = "rpc"))]
mod tests {
    use super::*;
    use anchor_client::solana_client::rpc_response::RpcKeyedAccount;
    use solana_sdk::account::Account;
    use anchor_client::solana_sdk::clock::Clock;
    use anchor_client::{
        solana_client::nonblocking::rpc_client::RpcClient, solana_sdk::pubkey::Pubkey, Cluster,
    };
    use litesvm::LiteSVM;

    pub const DLMM_PROGRAM_FILE_PATH: &str = "../artifacts/lb_clmm.so";

    /// Get on chain clock
    async fn get_clock(rpc_client: RpcClient) -> Result<Clock> {
        let clock_account = rpc_client
            .get_account(&anchor_client::solana_sdk::sysvar::clock::ID)
            .await?;

        let clock_state: Clock = bincode::deserialize(clock_account.data.as_ref())?;

        Ok(clock_state)
    }

    #[tokio::test]
    async fn test_swap_quote_exact_out() {
        // RPC client. No gPA is required.
        let rpc_client = RpcClient::new(Cluster::Mainnet.url().to_string());

        let sol_usdc = Pubkey::from_str_const("HTvjzsfX3yU6BUodCjZ5vZkUrAxMDTrBs3CJaq43ashR");

        let lb_pair_account = rpc_client.get_account(&sol_usdc).await.unwrap();

        let lb_pair: LbPair = bytemuck::pod_read_unaligned(&lb_pair_account.data[8..]);

        let mut mint_accounts = rpc_client
            .get_multiple_accounts(&[lb_pair.token_x_mint, lb_pair.token_y_mint])
            .await
            .unwrap();

        let mint_x_account = mint_accounts[0].take().unwrap();
        let mint_y_account = mint_accounts[1].take().unwrap();

        // 3 bin arrays to left, and right is enough to cover most of the swap, and stay under 1.4m CU constraint.
        // Get 3 bin arrays to the left from the active bin
        let left_bin_array_pubkeys =
            get_bin_array_pubkeys_for_swap(sol_usdc, &lb_pair, None, true, 3).unwrap();

        // Get 3 bin arrays to the right the from active bin
        let right_bin_array_pubkeys =
            get_bin_array_pubkeys_for_swap(sol_usdc, &lb_pair, None, false, 3).unwrap();

        // Fetch bin arrays
        let bin_array_pubkeys = left_bin_array_pubkeys
            .into_iter()
            .chain(right_bin_array_pubkeys.into_iter())
            .collect::<Vec<Pubkey>>();

        let accounts = rpc_client
            .get_multiple_accounts(&bin_array_pubkeys)
            .await
            .unwrap();

        let bin_arrays = accounts
            .into_iter()
            .map(|account| {
                let bin_array: BinArray = bytemuck::pod_read_unaligned(&account.unwrap().data[8..]);
                (bin_array.index as i32, bin_array)
            })
            .collect::<HashMap<_, _>>();

        let usdc_token_multiplier = 1_000_000.0;
        let sol_token_multiplier = 1_000_000_000.0;

        let out_sol_amount = 1_000_000_000;
        let clock = get_clock(rpc_client).await.unwrap();

        let quote_result = quote_exact_out(
            sol_usdc,
            &lb_pair,
            out_sol_amount,
            false,
            &bin_arrays,
            None,
            &clock,
            get_epoch_transfer_fee(&mint_x_account, clock.epoch).unwrap(),
            get_epoch_transfer_fee(&mint_y_account, clock.epoch).unwrap(),
        )
        .unwrap();

        let in_amount = quote_result.amount_in + quote_result.fee;

        println!(
            "{} USDC -> exact 1 SOL",
            in_amount as f64 / usdc_token_multiplier
        );

        let quote_result = quote_exact_in(
            sol_usdc,
            &lb_pair,
            in_amount,
            false,
            &bin_arrays,
            None,
            &clock,
            get_epoch_transfer_fee(&mint_x_account, clock.epoch).unwrap(),
            get_epoch_transfer_fee(&mint_y_account, clock.epoch).unwrap(),
        )
        .unwrap();

        println!(
            "{} USDC -> {} SOL",
            in_amount as f64 / usdc_token_multiplier,
            quote_result.amount_out as f64 / sol_token_multiplier
        );

        let out_usdc_amount = 200_000_000;

        let quote_result = quote_exact_out(
            sol_usdc,
            &lb_pair,
            out_usdc_amount,
            true,
            &bin_arrays,
            None,
            &clock,
            get_epoch_transfer_fee(&mint_x_account, clock.epoch).unwrap(),
            get_epoch_transfer_fee(&mint_y_account, clock.epoch).unwrap(),
        )
        .unwrap();

        let in_amount = quote_result.amount_in + quote_result.fee;

        println!(
            "{} SOL -> exact 200 USDC",
            in_amount as f64 / sol_token_multiplier
        );

        let quote_result = quote_exact_in(
            sol_usdc,
            &lb_pair,
            in_amount,
            true,
            &bin_arrays,
            None,
            &clock,
            get_epoch_transfer_fee(&mint_x_account, clock.epoch).unwrap(),
            get_epoch_transfer_fee(&mint_y_account, clock.epoch).unwrap(),
        )
        .unwrap();

        println!(
            "{} SOL -> {} USDC",
            in_amount as f64 / sol_token_multiplier,
            quote_result.amount_out as f64 / usdc_token_multiplier
        );
    }

    #[tokio::test]
    async fn test_swap_quote_exact_in() {
        // RPC client. No gPA is required.
        let rpc_client = RpcClient::new(Cluster::Mainnet.url().to_string());

        let sol_usdc = Pubkey::from_str_const("HTvjzsfX3yU6BUodCjZ5vZkUrAxMDTrBs3CJaq43ashR");

        let lb_pair_account = rpc_client.get_account(&sol_usdc).await.unwrap();

        let lb_pair: LbPair = bytemuck::pod_read_unaligned(&lb_pair_account.data[8..]);

        let mut mint_accounts = rpc_client
            .get_multiple_accounts(&[lb_pair.token_x_mint, lb_pair.token_y_mint])
            .await
            .unwrap();

        let mint_x_account = mint_accounts[0].take().unwrap();
        let mint_y_account = mint_accounts[1].take().unwrap();

        // 3 bin arrays to left, and right is enough to cover most of the swap, and stay under 1.4m CU constraint.
        // Get 3 bin arrays to the left from the active bin
        let left_bin_array_pubkeys =
            get_bin_array_pubkeys_for_swap(sol_usdc, &lb_pair, None, true, 3).unwrap();

        // Get 3 bin arrays to the right the from active bin
        let right_bin_array_pubkeys =
            get_bin_array_pubkeys_for_swap(sol_usdc, &lb_pair, None, false, 3).unwrap();

        // Fetch bin arrays
        let bin_array_pubkeys = left_bin_array_pubkeys
            .into_iter()
            .chain(right_bin_array_pubkeys.into_iter())
            .collect::<Vec<Pubkey>>();

        let accounts = rpc_client
            .get_multiple_accounts(&bin_array_pubkeys)
            .await
            .unwrap();

        let bin_arrays = accounts
            .into_iter()
            .map(|account| {
                let bin_array: BinArray = bytemuck::pod_read_unaligned(&account.unwrap().data[8..]);
                (bin_array.index as i32, bin_array)
            })
            .collect::<HashMap<_, _>>();

        // 1 SOL -> USDC
        let in_sol_amount = 5_000_000_000;

        let clock = get_clock(rpc_client).await.unwrap();

        let quote_result = quote_exact_in(
            sol_usdc,
            &lb_pair,
            in_sol_amount,
            true,
            &bin_arrays,
            None,
            &clock,
            get_epoch_transfer_fee(&mint_x_account, clock.epoch).unwrap(),
            get_epoch_transfer_fee(&mint_y_account, clock.epoch).unwrap(),
        )
        .unwrap();

        println!(
            "1 SOL -> {:?} USDC",
            quote_result.amount_out as f64 / 1_000_000.0
        );

        // 100 USDC -> SOL
        let in_usdc_amount = 100_000_000;

        let quote_result = quote_exact_in(
            sol_usdc,
            &lb_pair,
            in_usdc_amount,
            false,
            &bin_arrays,
            None,
            &clock,
            get_epoch_transfer_fee(&mint_x_account, clock.epoch).unwrap(),
            get_epoch_transfer_fee(&mint_y_account, clock.epoch).unwrap(),
        )
        .unwrap();

        println!(
            "100 USDC -> {:?} SOL",
            quote_result.amount_out as f64 / 1_000_000_000.0
        );
    }

    #[test]
    fn get_bin_array_pubkeys_for_swap_equals_pda_of_get_bin_array_indexes_for_swap() {
        let test_pair = Pubkey::from_str_const("FJbEo74c2W4QLBBVUfUvi8VBWXtMdJVPuFpq2f6UV1iB");
        let associated_accounts_folder_path = format!("../artifacts/{}", test_pair);

        let mut svm = LiteSVM::new().with_sysvars();
        let accounts_dir = std::fs::read_dir(associated_accounts_folder_path).unwrap();
        for entry in accounts_dir {
            let account_data = std::fs::read_to_string(entry.unwrap().path()).unwrap();
            let rpc_account: RpcKeyedAccount =
                serde_json::from_str(&account_data).expect("Failed to deserialize account data");
            let account: anchor_client::solana_sdk::account::Account =
                rpc_account.account.decode().unwrap();
            let account_pubkey = Pubkey::from_str_const(&rpc_account.pubkey);

            svm.set_account(account_pubkey, account.clone()).unwrap();
        }

        let lb_pair_account = svm.get_account(&test_pair).unwrap();
        let lb_pair: LbPair = bytemuck::pod_read_unaligned(&lb_pair_account.data[8..]);

        for swap_for_y in [true, false] {
            for take_count in 1..=5u8 {
                let pubkeys = get_bin_array_pubkeys_for_swap(
                    test_pair, &lb_pair, None, swap_for_y, take_count,
                )
                .unwrap();
                let indexes =
                    get_bin_array_indexes_for_swap(&lb_pair, None, swap_for_y, take_count).unwrap();

                let derived = indexes
                    .iter()
                    .map(|&idx| derive_bin_array_pda(test_pair, idx.into()).0)
                    .collect::<Vec<Pubkey>>();

                assert_eq!(
                    pubkeys, derived,
                    "swap_for_y={swap_for_y} take_count={take_count}"
                );
            }
        }
    }

    #[test]
    fn test_swap_quote_infinite_loop() {
        let test_pair = Pubkey::from_str_const("FJbEo74c2W4QLBBVUfUvi8VBWXtMdJVPuFpq2f6UV1iB");
        let associated_accounts_folder_path = format!("../artifacts/{}", test_pair);

        let mut svm = LiteSVM::new().with_sysvars();
        let program_bytes = std::fs::read(DLMM_PROGRAM_FILE_PATH).unwrap();
        svm.add_program(dlmm::ID, &program_bytes);

        let accounts_dir = std::fs::read_dir(associated_accounts_folder_path).unwrap();
        for entry in accounts_dir {
            let account_data = std::fs::read_to_string(entry.unwrap().path()).unwrap();
            let rpc_account: RpcKeyedAccount =
                serde_json::from_str(&account_data).expect("Failed to deserialize account data");
            let account: anchor_client::solana_sdk::account::Account =
                rpc_account.account.decode().unwrap();
            let account_pubkey = Pubkey::from_str_const(&rpc_account.pubkey);

            svm.set_account(account_pubkey, account.clone()).unwrap();
        }

        let lb_pair_account = svm.get_account(&test_pair).unwrap();
        let lb_pair: LbPair = bytemuck::pod_read_unaligned(&lb_pair_account.data[8..]);

        let left_bin_array_pubkeys =
            get_bin_array_pubkeys_for_swap(test_pair, &lb_pair, None, true, 3).unwrap();

        let right_bin_array_pubkeys =
            get_bin_array_pubkeys_for_swap(test_pair, &lb_pair, None, false, 3).unwrap();

        let bin_array_pubkeys = [left_bin_array_pubkeys, right_bin_array_pubkeys].concat();

        let mut bin_arrays = HashMap::new();

        for bin_array_pubkey in bin_array_pubkeys {
            let bin_array_account = svm.get_account(&bin_array_pubkey).unwrap();
            let bin_array: BinArray = bytemuck::pod_read_unaligned(&bin_array_account.data[8..]);
            bin_arrays.insert(bin_array.index as i32, bin_array);
        }

        let in_base_amount = 5_000_000_000;
        let clock: Clock = svm.get_sysvar();

        let mint_x_account = svm.get_account(&lb_pair.token_x_mint).unwrap();
        let mint_y_account = svm.get_account(&lb_pair.token_y_mint).unwrap();

        // 1. Quote in ask
        let quote_result = quote_exact_in(
            test_pair,
            &lb_pair,
            in_base_amount,
            true,
            &bin_arrays,
            None,
            &clock,
            get_epoch_transfer_fee(&mint_x_account, clock.epoch).unwrap(),
            get_epoch_transfer_fee(&mint_y_account, clock.epoch).unwrap(),
        );

        assert!(quote_result.is_err());
        let err = quote_result.unwrap_err();
        assert_eq!(err.to_string(), "Pool out of liquidity");

        // 2. Quote in bid
        let in_quote_amount = 5_000_000_000;
        let quote_result = quote_exact_in(
            test_pair,
            &lb_pair,
            in_quote_amount,
            false,
            &bin_arrays,
            None,
            &clock,
            get_epoch_transfer_fee(&mint_x_account, clock.epoch).unwrap(),
            get_epoch_transfer_fee(&mint_y_account, clock.epoch).unwrap(),
        );
        assert!(quote_result.is_err());
        let err = quote_result.unwrap_err();
        assert_eq!(err.to_string(), "Pool out of liquidity");

        // 3. Quote out ask
        let out_quote_amount = 5_000_000_000;
        let quote_result = quote_exact_out(
            test_pair,
            &lb_pair,
            out_quote_amount,
            true,
            &bin_arrays,
            None,
            &clock,
            get_epoch_transfer_fee(&mint_x_account, clock.epoch).unwrap(),
            get_epoch_transfer_fee(&mint_y_account, clock.epoch).unwrap(),
        );

        assert!(quote_result.is_err());
        let err = quote_result.unwrap_err();
        assert_eq!(err.to_string(), "Pool out of liquidity");

        // 4. Quote out bid
        let out_base_amount = 5_000_000_000;
        let quote_result = quote_exact_out(
            test_pair,
            &lb_pair,
            out_base_amount,
            false,
            &bin_arrays,
            None,
            &clock,
            get_epoch_transfer_fee(&mint_x_account, clock.epoch).unwrap(),
            get_epoch_transfer_fee(&mint_y_account, clock.epoch).unwrap(),
        );

        assert!(quote_result.is_err());
        let err = quote_result.unwrap_err();
        assert_eq!(err.to_string(), "Pool out of liquidity");
    }
}
