mod cmd;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "lin", version, about = "The Lin language compiler and toolchain")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Compile a .lin source file to a native binary
    Build(cmd::build::BuildArgs),
    /// Type-check a .lin source file without producing a binary
    Check(cmd::check::CheckArgs),
    /// Compile and run a .lin source file
    Run(cmd::run::RunArgs),
    /// Run *.test.lin files
    Test(cmd::test::TestArgs),
    /// Watch for file changes and re-run a command
    Watch(cmd::watch::WatchArgs),
    /// Remove .lin-cache directories and build artefacts
    Clean(cmd::clean::CleanArgs),
    /// Format .lin source files
    Fmt(cmd::fmt::FmtArgs),
    /// Insert `return` into block-bodied functions written before the `return` statement existed
    MigrateReturn(cmd::migrate_return::MigrateReturnArgs),
    /// Update this lin install to the newest stable release
    Update(cmd::update::UpdateArgs),
    /// Print the lin version, or switch this install to another release (`X.Y.Z` or `latest`)
    Version(cmd::update::VersionArgs),
}

fn main() {
    // Hidden internal entry points (COMPILER.md § Bundled linker), handled before clap so their arguments (raw ld.lld
    // flags) are passed through untouched: the embedded linker, and the runtime stamp that
    // scripts/build-toolchain.sh records in the bundled toolchain.
    let first = std::env::args_os().nth(1);
    match first.as_ref().and_then(|a| a.to_str()) {
        Some(lin_compile::LLD_SUBCOMMAND) => {
            let args: Vec<String> = std::env::args_os().skip(2).map(|a| a.to_string_lossy().into_owned()).collect();
            std::process::exit(lin_compile::run_embedded_lld(&args))
        }
        Some(lin_compile::STAMP_SUBCOMMAND) => {
            println!("{}", lin_compile::RUNTIME_STAMP);
            return;
        }
        _ => {}
    }

    let cli = Cli::parse();
    match cli.command {
        Commands::Build(args) => cmd::build::run(&args),
        Commands::Check(args) => cmd::check::run(&args),
        Commands::Run(args) => cmd::run::run(&args),
        Commands::Test(args) => cmd::test::run(&args),
        Commands::Watch(args) => cmd::watch::run(&args),
        Commands::Clean(args) => cmd::clean::run(&args),
        Commands::Fmt(args) => cmd::fmt::run(&args),
        Commands::MigrateReturn(args) => cmd::migrate_return::run(&args),
        Commands::Update(args) => cmd::update::run_update(&args),
        Commands::Version(args) => cmd::update::run_version(&args),
    }
}
