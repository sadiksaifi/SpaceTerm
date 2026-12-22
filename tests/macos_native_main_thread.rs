#![allow(dead_code, unused_imports, unused_variables)]

include!("../src/application_modules.rs");

fn main() {
    platform::native_main_thread_tests::run();
}
