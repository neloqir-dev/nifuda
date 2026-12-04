// Windows でコンソールの黒い窓を出さない
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    nifuda_lib::run()
}
