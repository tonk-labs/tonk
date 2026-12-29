S=/tmp/claude-0/s/425172827067/scratchpad; L=$S/m4.log; echo start > $L; while ! grep -q ^ALL $S/m3.log; do sleep 5; done
. $S/tonk.env; export CARGO_BUILD_JOBS=4 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
cd $S/tmn; git checkout -q -- .; python3 $S/zztrips.py $S/tmn; git ls-files -z | xargs -0 touch -c
cargo test --locked -p tonk-ui --lib --features integration-tests,connection-invites --no-run > $S/m1.t5 2>&1; echo "program 0.5 $? $(date -u +%H:%M)" >> $L; grep -E "^error" -A9 $S/m1.t5 | head -60 >> $L
P=$(grep -oE "/[^ )]*tonk_ui-[0-9a-f]+" $S/m1.t5 | tail -1); [ -f "$P" ] && cp $P $S/prog5trips; echo ALL >> $L
