fn main() {
    println!("cargo:rustc-link-arg-cdylib=/DELAYLOAD:tidewalk-probe-delayed.dll");
    println!("cargo:rustc-link-lib=delayimp");
}
