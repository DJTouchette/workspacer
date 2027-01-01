set -x
R=/home/user/rev
export CARGO_PROFILE_DEV_DEBUG=line-tables-only CARGO_INCREMENTAL=0
for v in new c27 d86; do
  mkdir -p $R/bin/$v
  (cd $R/$v/services/hub-rs && CARGO_TARGET_DIR=$R/target cargo build --bins) && cp $R/target/debug/workspacer-rust $R/bin/$v/ || echo FAIL hub $v
  (cd $R/$v/crates/workspacer-shim && CARGO_TARGET_DIR=$R/target cargo build --bins) && cp $R/target/debug/wks-shim $R/bin/$v/ || echo FAIL shim $v
  echo BUILT $v
done
