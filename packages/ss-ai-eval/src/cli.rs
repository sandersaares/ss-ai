//! Command-line parsing for the evaluator scaffold.

use std::ffi::OsString;
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};
use ohno::AppError;
use ss_ai_runtime::{ErrorKind, fail};

use crate::check;
use crate::grade;
use crate::prepare;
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
        Command::Check(args) => check::execute_file(&args.spec),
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
            GradeCommand::ReviewPhase3(args) => {
                grade::review_phase3::grade(&Context::load()?, &args.expect)
            }
            GradeCommand::ReviewHelloRobots(args) => {
                if args.preflight {
                    grade::review_hello_robots::preflight(&args.expect)
                } else {
                    grade::review_hello_robots::grade(&Context::load()?, &args.expect)
                }
            }
            GradeCommand::ReviewDeepScope(args) => {
                let context = Context::load()?;
                grade::review_deep::grade(&context.workspace_dir, &args.expect)
            }
            GradeCommand::ReviewProactorClosedTarget(args) => {
                grade::review_proactor::grade(&Context::load()?, &args.expect)
            }
            GradeCommand::TestAuditContinuation(args) => {
                grade::test_audit::grade_continuation(&Context::load()?, &args.expect)
            }
            GradeCommand::TestAuditWorkflow(args) => {
                grade::test_audit::grade_workflow(&Context::load()?, &args.expect)
            }
        },
        Command::Prepare { command } => match command {
            PrepareCommand::ReviewPhase3(args) => {
                prepare::review_phase3::prepare(args.output_root.as_deref())
            }
            PrepareCommand::ReviewHelloRobots(args) => {
                prepare::review_hello_robots::prepare(args.output_root.as_deref())
            }
            PrepareCommand::ReviewDeepScope(args) => {
                prepare::review_deep::prepare(args.output_root.as_deref())
            }
            PrepareCommand::ReviewProactorClosedTarget(args) => {
                prepare::review_proactor::prepare(args.output_root.as_deref())
            }
        },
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
    /// Runs a generic declarative check specification.
    Check(CheckArgs),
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

#[derive(Debug, Args)]
struct CheckArgs {
    /// Declarative check specification JSON file.
    #[arg(long, required = true)]
    spec: PathBuf,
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
    /// Grades test-audit continuation behavior.
    TestAuditContinuation(GradeArgs),
    /// Grades completed test-audit workflow behavior.
    TestAuditWorkflow(GradeArgs),
}

#[derive(Debug, Subcommand)]
enum PrepareCommand {
    /// Prepares review phase-three fixtures.
    ReviewPhase3(PrepareArgs),
    /// Prepares hello-robots fixtures.
    ReviewHelloRobots(PrepareArgs),
    /// Prepares deep-review fixtures.
    ReviewDeepScope(PrepareArgs),
    /// Prepares proactor closed-target fixtures.
    ReviewProactorClosedTarget(PrepareArgs),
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
