use crate::*;
use commons::dlmm::accounts::{BinArray, BinArrayBitmapExtension};
use solana_sdk::account::Account as SolanaAccount;
use solana_sdk::program_option::COption;
use solana_sdk::program_pack::Pack;
use solana_sdk::compute_budget::ComputeBudgetInstruction;
use solana_sdk::signature::Keypair;
use solana_sdk::transaction::Transaction;

const DIR: &str = "aRCaRJxZBW1vMBusNpvsyrZKgzXUhtyKuQVdmBYrfTm";

struct GappedPair {
    lb_pair: Pubkey,
    bitmap_extension: Pubkey,
    reserve_x: Pubkey,
    reserve_y: Pubkey,
    token_x_mint: Pubkey,
    token_y_mint: Pubkey,
    oracle: Pubkey,
    bin_arrays: Vec<(i32, Pubkey)>,
    user: Keypair,
    user_token_in: Pubkey,
    user_token_out: Pubkey,
}

fn spl_token_account(mint: Pubkey, owner: Pubkey, amount: u64) -> SolanaAccount {
    let state = spl_token::state::Account {
        mint,
        owner,
        amount,
        delegate: COption::None,
        state: spl_token::state::AccountState::Initialized,
        is_native: COption::None,
        delegated_amount: 0,
        close_authority: COption::None,
    };
    let mut data = vec![0u8; spl_token::state::Account::LEN];
    spl_token::state::Account::pack(state, &mut data).unwrap();
    SolanaAccount {
        lamports: LAMPORTS_PER_SOL,
        data,
        owner: spl_token::id(),
        executable: false,
        rent_epoch: 0,
    }
}

/// A live mainnet pool whose bitmap names `-43` and then `-49`: the five arrays between
/// them were never initialized, so a downward swap deep enough to leave `-43` has to be
/// handed a tail with a hole in it.
fn setup_gapped_pair() -> (ProgramTest, GappedPair) {
    let mut test = ProgramTest::default();
    test.prefer_bpf(true);
    test.add_program("./tests/artifacts/lb_clmm_prod", dlmm::ID, None);

    let lb_pair = Pubkey::from_str_const("aRCaRJxZBW1vMBusNpvsyrZKgzXUhtyKuQVdmBYrfTm");
    let bitmap_extension = Pubkey::from_str_const("H67CZZRFHh8u3qPMSdCbEGrmfAEfKuerjc1HKQadynrz");
    let reserve_x = Pubkey::from_str_const("8kEb5pKLirr8ZAm7TDRbv7d5pdrMg5ZuuVfsThHqvRhH");
    let reserve_y = Pubkey::from_str_const("2KhkggzbKL1pgVWcMGyutcd9rBTDea6wcUTrbZTYBPhb");
    let token_x_mint = Pubkey::from_str_const("61V8vBaqAGMpgDQi4JcAwo1dmBGHsyhzodcPqnEVpump");
    let token_y_mint = Pubkey::from_str_const("EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v");
    let oracle = Pubkey::from_str_const("yVwGSuH2sriJoXxQtN1nE9LL6pE7WaZW9undHWUsycm");

    let bin_arrays: Vec<(i32, Pubkey)> = vec![
        (-36, Pubkey::from_str_const("EnCfEEHr9pm7TodCimF717XH3aYSzCxe8qz81djXypjq")),
        (-37, Pubkey::from_str_const("6LWBMCoZ8gPHox2Qx6XGbR96H4WSy21Y6LkaoCss65J2")),
        (-38, Pubkey::from_str_const("59DhssAY7rbdCHTAhHMC9y3rNgnnSFzFtiCXyakiBVMR")),
        (-39, Pubkey::from_str_const("3QFuB5YZTAtGhZaTk1tLb8RRvNPxGr8MJe4HTLCL6ZPz")),
        (-40, Pubkey::from_str_const("Gp4XgHtKRQ8C2fWikpxBCQEs29eMPjGwKUqFRjPJLtpk")),
        (-41, Pubkey::from_str_const("4uW9DLK2eFThwjkKpULZpeRkBpeCk39f1e91CCrVoCJ8")),
        (-42, Pubkey::from_str_const("6gESWvRUjURmqyh8WuYnE4jfqFLfo886LKD2z76mU8xJ")),
        (-43, Pubkey::from_str_const("GXCnuuPyykEgrCyU6BRD99pEhVw2oFBvhSEvk8eeHF43")),
        (-49, Pubkey::from_str_const("2xPvdtqAdgFRUiUoi1muktxHuthpiJm5GGei7a4F3s78")),
        (-50, Pubkey::from_str_const("B8JmAYa2afbme5UR9XZpnyFyyc2bkb6zDrvaJZhyY1SZ")),
        (-51, Pubkey::from_str_const("2mgFC4LVFNDMXHvhLk59q2CC5D2mcgx6unYCVoyg17q6")),
        (-54, Pubkey::from_str_const("E3YH5vXCWkByEmWVhZGXyX3cDqAt2HnciVpe4frifT6V")),
        (-55, Pubkey::from_str_const("sWwvE63mcry711EbdMSh54UhEJTR88HW43jtZxxK65f")),
    ];

    for (key, file, owner) in [
        (lb_pair, "lb_pair.bin", dlmm::ID),
        (bitmap_extension, "bitmap_ext.bin", dlmm::ID),
        (oracle, "oracle.bin", dlmm::ID),
        (reserve_x, "reserve_x.bin", spl_token::id()),
        (reserve_y, "reserve_y.bin", spl_token::id()),
        (token_x_mint, "mint_x.bin", spl_token::id()),
        (token_y_mint, "mint_y.bin", spl_token::id()),
    ] {
        test.add_account_with_file_data(
            key,
            10 * LAMPORTS_PER_SOL,
            owner,
            &format!("{DIR}/{file}"),
        );
    }
    for (index, key) in &bin_arrays {
        test.add_account_with_file_data(
            *key,
            10 * LAMPORTS_PER_SOL,
            dlmm::ID,
            &format!("{DIR}/bin_array_{index}.bin"),
        );
    }

    let user = Keypair::new();
    let user_token_in = Pubkey::new_unique();
    let user_token_out = Pubkey::new_unique();
    test.add_account(
        user_token_in,
        spl_token_account(token_x_mint, user.pubkey(), u64::MAX / 4),
    );
    test.add_account(
        user_token_out,
        spl_token_account(token_y_mint, user.pubkey(), 0),
    );
    test.add_account(
        user.pubkey(),
        SolanaAccount {
            lamports: 100 * LAMPORTS_PER_SOL,
            data: vec![],
            owner: solana_sdk::system_program::id(),
            executable: false,
            rent_epoch: 0,
        },
    );

    (
        test,
        GappedPair {
            lb_pair,
            bitmap_extension,
            reserve_x,
            reserve_y,
            token_x_mint,
            token_y_mint,
            oracle,
            bin_arrays,
            user,
            user_token_in,
            user_token_out,
        },
    )
}

fn swap_ix(pair: &GappedPair, tail: &[Pubkey], amount_in: u64, min_amount_out: u64) -> Instruction {
    let (event_authority, _) = derive_event_authority_pda();
    let mut accounts = dlmm::client::accounts::Swap2 {
        lb_pair: pair.lb_pair,
        oracle: pair.oracle,
        bin_array_bitmap_extension: Some(pair.bitmap_extension),
        reserve_x: pair.reserve_x,
        reserve_y: pair.reserve_y,
        user_token_in: pair.user_token_in,
        user_token_out: pair.user_token_out,
        token_x_mint: pair.token_x_mint,
        token_y_mint: pair.token_y_mint,
        host_fee_in: Some(dlmm::ID),
        user: pair.user.pubkey(),
        token_x_program: spl_token::id(),
        token_y_program: spl_token::id(),
        program: dlmm::ID,
        event_authority,
        memo_program: spl_memo::ID,
    }
    .to_account_metas(None);
    accounts.extend(tail.iter().map(|k| AccountMeta::new(*k, false)));

    Instruction {
        program_id: dlmm::ID,
        accounts,
        data: dlmm::client::args::Swap2 {
            amount_in,
            min_amount_out,
            remaining_accounts_info: RemainingAccountsInfo { slices: vec![] },
        }
        .data(),
    }
}

#[tokio::test]
async fn a_tail_with_a_hole_in_it_prices_on_chain_exactly_as_the_quote_that_walked_it() {
    let (test, pair) = setup_gapped_pair();
    let (mut banks_client, payer, _blockhash) = test.start().await;

    let held: Vec<Pubkey> = pair.bin_arrays.iter().map(|(_, k)| *k).collect();
    let (lb_pair_state, bin_arrays, mint_x_account, mint_y_account, clock) =
        fetch_swap_state(&mut banks_client, pair.lb_pair, &held).await;

    let extension_account = fetch_account(&mut banks_client, pair.bitmap_extension).await;
    let extension: BinArrayBitmapExtension =
        bytemuck::pod_read_unaligned(&extension_account.data[8..]);

    let swap_for_y = true;
    let walk = commons::quote::get_bin_array_indexes_for_swap(
        &lb_pair_state,
        Some(&extension),
        swap_for_y,
        13,
    )
    .unwrap();
    println!("bitmap walk (swap_for_y): {walk:?}");

    let (before, after) = walk
        .windows(2)
        .find(|w| (w[0] - w[1]).abs() > 1)
        .map(|w| (w[0], w[1]))
        .expect("this fixture exists to carry a hole");
    println!("walk jumps {before} -> {after}");

    let tail: Vec<Pubkey> = walk
        .iter()
        .map(|index| {
            pair.bin_arrays
                .iter()
                .find(|(i, _)| i == index)
                .unwrap_or_else(|| panic!("recording is missing bin array {index}"))
                .1
        })
        .collect();

    let mint_x_fee = commons::get_epoch_transfer_fee(&mint_x_account, clock.epoch).unwrap();
    let mint_y_fee = commons::get_epoch_transfer_fee(&mint_y_account, clock.epoch).unwrap();
    let quote_at = |amount_in: u64| {
        commons::quote::quote_exact_in(
            pair.lb_pair,
            &lb_pair_state,
            amount_in,
            swap_for_y,
            &bin_arrays,
            Some(&extension),
            &clock,
            mint_x_fee,
            mint_y_fee,
        )
        .ok()
    };
    let terminal_array = |amount_in: u64| {
        quote_at(amount_in)
            .map(|q| BinArray::bin_id_to_bin_array_index(q.terminal_active_id).unwrap())
    };
    let bisect = |mut lo: u64, mut hi: u64, holds: &dyn Fn(u64) -> bool| {
        for _ in 0..64 {
            if hi - lo <= 1 {
                break;
            }
            let mid = lo + (hi - lo) / 2;
            if holds(mid) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        lo
    };

    let dust = 1_000_000u64;
    let max_priceable = bisect(dust, u64::MAX / 8, &|a| quote_at(a).is_some());

    // Deep enough to walk the whole near side of the hole and land on its last array,
    // which is where the tail's own hole starts mattering to the account list.
    let near_side = bisect(dust, max_priceable, &|a| {
        terminal_array(a).is_some_and(|t| t > before)
    }) + 1;
    let quote = quote_at(near_side).expect("the near-side amount prices");
    let landed_on = BinArray::bin_id_to_bin_array_index(quote.terminal_active_id).unwrap();
    println!(
        "near-side input {near_side} -> bin {} (array {landed_on}), out {}",
        quote.terminal_active_id, quote.amount_out
    );
    assert!(
        landed_on <= before && landed_on > after,
        "this amount must land on the near lip of the hole, not short of it and not past it"
    );

    let before_out = fetch_token_account_state(&mut banks_client, pair.user_token_out)
        .await
        .amount;

    process_and_assert_ok(
        &[
            ComputeBudgetInstruction::set_compute_unit_limit(1_400_000),
            swap_ix(&pair, &tail, near_side, 0),
        ],
        &payer,
        &[&pair.user],
        &mut banks_client,
    )
    .await;

    let after_out = fetch_token_account_state(&mut banks_client, pair.user_token_out)
        .await
        .amount;
    assert_eq!(
        after_out - before_out,
        quote.amount_out,
        "the program paid a different amount than the quote that walked the same tail"
    );

    let moved = fetch_lb_pair(&mut banks_client, pair.lb_pair).await;
    assert_eq!(
        BinArray::bin_id_to_bin_array_index(moved.active_id).unwrap(),
        landed_on,
        "the pool did not end where the quote said it would"
    );
}

#[tokio::test]
async fn crossing_the_hole_is_stopped_by_the_compute_ceiling_not_by_the_account_tail() {
    let (test, pair) = setup_gapped_pair();
    let (mut banks_client, payer, _blockhash) = test.start().await;

    let held: Vec<Pubkey> = pair.bin_arrays.iter().map(|(_, k)| *k).collect();
    let (lb_pair_state, bin_arrays, mint_x_account, mint_y_account, clock) =
        fetch_swap_state(&mut banks_client, pair.lb_pair, &held).await;
    let extension_account = fetch_account(&mut banks_client, pair.bitmap_extension).await;
    let extension: BinArrayBitmapExtension =
        bytemuck::pod_read_unaligned(&extension_account.data[8..]);

    let walk =
        commons::quote::get_bin_array_indexes_for_swap(&lb_pair_state, Some(&extension), true, 13)
            .unwrap();
    let (_, after) = walk
        .windows(2)
        .find(|w| (w[0] - w[1]).abs() > 1)
        .map(|w| (w[0], w[1]))
        .expect("this fixture exists to carry a hole");
    let tail: Vec<Pubkey> = walk
        .iter()
        .map(|index| pair.bin_arrays.iter().find(|(i, _)| i == index).unwrap().1)
        .collect();

    let mint_x_fee = commons::get_epoch_transfer_fee(&mint_x_account, clock.epoch).unwrap();
    let mint_y_fee = commons::get_epoch_transfer_fee(&mint_y_account, clock.epoch).unwrap();
    let crosses = |amount_in: u64| {
        commons::quote::quote_exact_in(
            pair.lb_pair,
            &lb_pair_state,
            amount_in,
            true,
            &bin_arrays,
            Some(&extension),
            &clock,
            mint_x_fee,
            mint_y_fee,
        )
        .ok()
        .is_some_and(|q| {
            BinArray::bin_id_to_bin_array_index(q.terminal_active_id).unwrap() <= after
        })
    };
    let mut lo = 1_000_000u64;
    let mut hi = 1_098_914_489_264u64;
    assert!(crosses(hi), "the deepest priceable input must reach past the hole");
    for _ in 0..64 {
        if hi - lo <= 1 {
            break;
        }
        let mid = lo + (hi - lo) / 2;
        if crosses(mid) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    println!("smallest input that crosses the hole: {hi}");

    let recent_blockhash = banks_client.get_latest_blockhash().await.unwrap();
    let tx = Transaction::new_signed_with_payer(
        &[
            ComputeBudgetInstruction::set_compute_unit_limit(1_400_000),
            swap_ix(&pair, &tail, hi, 0),
        ],
        Some(&payer.pubkey()),
        &[&payer, &pair.user],
        recent_blockhash,
    );
    let err = banks_client
        .process_transaction(tx)
        .await
        .expect_err("crossing this hole costs more than the protocol allows");
    let text = format!("{err:?}");
    assert!(
        text.contains("ProgramFailedToComplete"),
        "the tail carries every array the walk names, so the only thing left to stop this \
         swap is the compute ceiling; got {text}"
    );
}

#[tokio::test]
async fn a_dust_swap_is_not_refused_for_carrying_the_far_side_of_the_hole() {
    let (test, pair) = setup_gapped_pair();
    let (mut banks_client, payer, _blockhash) = test.start().await;

    let held: Vec<Pubkey> = pair.bin_arrays.iter().map(|(_, k)| *k).collect();
    let (lb_pair_state, _bin_arrays, _mint_x, _mint_y, _clock) =
        fetch_swap_state(&mut banks_client, pair.lb_pair, &held).await;

    let extension_account = fetch_account(&mut banks_client, pair.bitmap_extension).await;
    let extension: BinArrayBitmapExtension =
        bytemuck::pod_read_unaligned(&extension_account.data[8..]);

    let walk =
        commons::quote::get_bin_array_indexes_for_swap(&lb_pair_state, Some(&extension), true, 8)
            .unwrap();
    assert!(
        walk.windows(2).any(|w| (w[0] - w[1]).abs() > 1),
        "the fixture must carry a hole for this to test anything"
    );

    let tail: Vec<Pubkey> = walk
        .iter()
        .map(|index| {
            pair.bin_arrays
                .iter()
                .find(|(i, _)| i == index)
                .unwrap()
                .1
        })
        .collect();

    process_and_assert_ok(
        &[swap_ix(&pair, &tail, 1_000_000, 0)],
        &payer,
        &[&pair.user],
        &mut banks_client,
    )
    .await;
}
