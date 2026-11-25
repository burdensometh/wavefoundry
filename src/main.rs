fn main() {
    std::process::exit(wavefoundry::cli::run(std::env::args_os().skip(1)));
}
