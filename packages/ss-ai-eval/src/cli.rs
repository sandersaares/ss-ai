//! Command-line parsing for the evaluator scaffold.

use std::ffi::OsString;
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};
use ohno::AppError;
use ss_ai_runtime::{ErrorKind, fail};

use crate::grade;
use crate::waza::Context;

/// Runs the eval tool command-line contract.
pub fn run_cli(arguments: impl IntoIterator<Item = OsString>) -> Result<(), AppError> {
    let cli = Cli::try_parse_from(arguments).map_err(|error| {
        fail(
            ErrorKind::InvalidInput,
            format!("Invalid eval tool arguments: {error}"),
        )
    })?;
    match cli.command {
        Command::Grade { command } => match command {
            GradeCommand::CargoTidy(args) => {
                let context = Context::load()?;
                grade::cargo_tidy::grade(&context.workspace_dir, &args.expect)
            }
            GradeCommand::MutantDecision(args) => {
                let context = Context::load()?;
                grade::mutant_decision::grade(&context.workspace_dir, &args.expect)
            }
            GradeCommand::ReviewDelivery(args) => {
                grade::review_delivery::grade(&Context::load()?, &args.expect)
            }
            GradeCommand::ReviewDeepScope(args) => {
                let context = Context::load()?;
                grade::review_deep::grade(&context.workspace_dir, &args.expect)
            }
            GradeCommand::ReviewProactorClosedTarget(args) => {
                grade::review_proactor::grade(&Context::load()?, &args.expect)
            }
            command => Err(fail(
                ErrorKind::InvalidInput,
                format!(
                    "Grade subcommand '{}' is not implemented in this scaffold",
                    command.name()
                ),
            )),
        },
        Command::Prepare { command } => Err(fail(
            ErrorKind::InvalidInput,
            format!(
                "Prepare subcommand '{}' is not implemented in this scaffold",
                command.name()
            ),
        )),
    }
}

#[derive(Debug, Parser)]
#[command(name = "ss-ai-eval", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Grades a Waza evaluation outcome.
    Grade {
        #[command(subcommand)]
        command: GradeCommand,
    },
    /// Prepares deterministic Waza fixtures.
    Prepare {
        #[command(subcommand)]
        command: PrepareCommand,
    },
}

#[derive(Debug, Subcommand)]
enum GradeCommand {
    /// Grades Cargo dependency tidy behavior.
    CargoTidy(GradeArgs),
    /// Grades a mutation-testing decision.
    MutantDecision(GradeArgs),
    /// Grades review phase-three artifacts.
    ReviewPhase3(GradeArgs),
    /// Grades final review delivery.
    ReviewDelivery(GradeArgs),
    /// Grades the hello-robots review workflow.
    ReviewHelloRobots(HelloRobotsGradeArgs),
    /// Grades reduced-guidance deep review scope.
    ReviewDeepScope(GradeArgs),
    /// Grades closed-target proactor behavior.
    ReviewProactorClosedTarget(GradeArgs),
    /// Grades test-audit workflow behavior.
    TestAudit(GradeArgs),
}

#[derive(Debug, Subcommand)]
enum PrepareCommand {
    /// Prepares review phase-three fixtures.
    ReviewPhase3(PrepareArgs),
    /// Prepares hello-robots fixtures.
    ReviewHelloRobots(PrepareArgs),
    /// Prepares deep-review fixtures.
    ReviewDeep(PrepareArgs),
    /// Prepares proactor closed-target fixtures.
    ReviewProactor(PrepareArgs),
}

#[derive(Debug, Args)]
struct GradeArgs {
    /// Declarative grading expectation JSON file.
    #[arg(long, required = true)]
    expect: PathBuf,
}

#[derive(Debug, Args)]
struct HelloRobotsGradeArgs {
    /// Declarative grading expectation JSON file.
    #[arg(long, required = true)]
    expect: PathBuf,
    /// Runs preflight-only validation.
    #[arg(long)]
    preflight: bool,
}

#[derive(Debug, Args)]
struct PrepareArgs {
    /// Optional output directory for prepared fixtures.
    #[arg(long)]
    output_root: Option<PathBuf>,
}

impl GradeCommand {
    fn name(&self) -> &'static str {
        match self {
            Self::CargoTidy(_) => "cargo-tidy",
            Self::MutantDecision(_) => "mutant-decision",
            Self::ReviewPhase3(_) => "review-phase3",
            Self::ReviewDelivery(_) => "review-delivery",
            Self::ReviewHelloRobots(_) => "review-hello-robots",
            Self::ReviewDeepScope(_) => "review-deep-scope",
            Self::ReviewProactorClosedTarget(_) => "review-proactor-closed-target",
            Self::TestAudit(_) => "test-audit",
        }
    }
}

impl PrepareCommand {
    fn name(&self) -> &'static str {
        match self {
            Self::ReviewPhase3(_) => "review-phase3",
            Self::ReviewHelloRobots(_) => "review-hello-robots",
            Self::ReviewDeep(_) => "review-deep",
            Self::ReviewProactor(_) => "review-proactor",
        }
    }
}
