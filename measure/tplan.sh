# the measurement: both versions in turn on an idle machine
S=/tmp/claude-0/s/425172827067/scratchpad; mkdir -p $S/tr
while ! grep -q ^ALL $S/m4.log; do sleep 5; done
rm -rf $S/tr/05 $S/tr/06; one() { v=$1; shift; bash $S/trips1.sh $v $1; D=$S/tr/$v; mkdir -p $S/tr/$v-$2; mv $D/$1.* $S/tr/$v-$2/ 2>/dev/null; bash $S/oldcd.sh; rm -rf $S/tmpt/tonk-e2e-* ; }
export ZZ_BIG ZZ_DELAY
ZZ_BIG=100 ZZ_DELAY=100; for i in 1 2 3 4 5; do [ $((i%2)) = 1 ] && o="06 05" || o="05 06"; for v in $o; do one $v r$i d100; done; done
ZZ_DELAY=0; for i in 1 2 3; do for v in 05 06; do one $v r$i d0; done; done
ZZ_DELAY=100 ZZ_BIG=10; for i in 1 2 3; do for v in 06 05; do one $v r$i small; done; done
echo ALL >> $S/tr/log
