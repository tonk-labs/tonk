# tonk on dialog 0.5 against 0.6, round trips and time

Not finished, and no row has been published. `zz_trips` in
`rust/tonk-ui/src/account_flow.rs` is the run; this checkout is the 0.5 side.

1. In a checkout of the other side, `python3 zztrips.py <checkout>` puts the
   same run and the server's delay in. Build its app with
   `trunk build --release` and its test program with
   `cargo test --locked -p tonk-ui --lib --features integration-tests,connection-invites --no-run`.
2. `trips1.sh 05 1` is one run of one side. Its paths (`S`, the two apps, the
   two `tonk` programs) are those of the machine it was written on.
   `ZZ_DELAY` is the milliseconds put on each request, `ZZ_BIG` the lines of
   the large space in hundreds.
3. `tplan.sh` is every run, both sides in turn, on a machine that does nothing
   else. `tripsum.py 05=<dir> 06=<dir>` prints medians and the spread.
