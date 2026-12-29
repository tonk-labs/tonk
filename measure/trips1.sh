# trips1.sh VERSION RUN : one run of zz_trips; VERSION 05 (tonk main on dialog 0.5.0) or 06
S=/tmp/claude-0/s/425172827067/scratchpad; . $S/bw.env; D=$S/tr/$1; mkdir -p $D; rm -f $D/$2.*
case $1 in 05) W=$S/tmn; export TONK_UI_TEST_ARTIFACT=$S/dist052 TONK_BIN=$S/old/tonk; X=$S/prog5trips;; 06) W=$S/tk3; export TONK_UI_TEST_ARTIFACT=$S/dist6t TONK_BIN=$S/mg/tonk7m; X=$S/prog6trips;; esac
export CARGO_MANIFEST_DIR=$W/rust/tonk-ui ZZ_LOG=$D/$2.log ZZ_DELAY=${ZZ_DELAY-100} ZZ_BIG=${ZZ_BIG-10}; cd $W/rust/tonk-ui
timeout -k 5 1200 $X --exact account_flow::tests::zz_trips --test-threads=1 --nocapture > $D/$2.out 2>&1; echo "$1 $2 exit $? $(date -u +%H:%M)" >> $S/tr/log
