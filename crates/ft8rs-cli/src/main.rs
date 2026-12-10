use std::cell::RefCell;
use std::io;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::time::Duration;

use clap::{Args, Parser, Subcommand};

mod output;
mod output_cli;

use ft8rs::input::{
    decode_wav_file_streaming_tagged, infer_start_time_from_path, FileDecodeOptions,
};
use ft8rs::stream::{DecodeProfile, StreamDecodeConfig};
use ft8rs::SlotTimestamp;
use ft8rs_engine::{
    decode_flexradio_streaming_tagged, decode_soundcard_streaming_tagged, discover_flexradios,
    list_soundcards, query_flexradio, FlexDecodeOptions, InputChannel, SoundcardDecodeOptions,
    SoundcardFormatInfo, DEFAULT_FLEX_PORT,
};

use output::{Outputs, UdpConfig};

const VERSION: &str = env!("FT8RS_VERSION");
const DX_MONITOR_WATCHDOG_MS: u64 = 12_000;

#[derive(Parser)]
#[command(name = "ft8rs-cli", version = VERSION, about = "FT8 streaming decoder")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Decode a WAV file as a timestamped FT8 stream
    File(FileArgs),
    /// List or monitor live audio input devices
    Monitor(MonitorArgs),
    /// Connect directly to a FlexRadio over the network (SmartSDR DAX VITA-49) and decode FT8
    Flex(FlexArgs),
    /// Show copyright, license, and attribution information
    License,
}

#[derive(Args)]
struct FileArgs {
    /// Input WAV file
    input: PathBuf,

    #[command(flatten, next_help_heading = "Decode context")]
    decode: DecodeArgs,

    /// Timestamp for the first decoded slot, e.g. 230208_140300 or 140300.
    /// If omitted, ft8.rs tries to infer it from the file name.
    #[arg(
        short = 's',
        long,
        value_name = "YYMMDD_HHMMSS|HHMMSS",
        help_heading = "Input"
    )]
    start_time: Option<String>,
}

#[derive(Args, Clone, Debug)]
struct DecodeArgs {
    /// Decode profile: wsjtx, wsjtx-plus, jtdx, hybrid, or dx.
    #[arg(long, default_value = "wsjtx", help_heading = "Decode")]
    profile: String,

    /// My callsign, used by AP decode and hash-call unpacking.
    #[arg(short = 'c', long, help_heading = "Decode context")]
    my_call: Option<String>,

    /// My grid locator, retained in the decode config.
    #[arg(short = 'G', long, help_heading = "Decode context")]
    my_grid: Option<String>,

    /// His callsign, used by AP decode and hash-call unpacking.
    #[arg(short = 'x', long, help_heading = "Decode context")]
    his_call: Option<String>,

    /// His grid locator, retained in the decode config.
    #[arg(short = 'g', long, help_heading = "Decode context")]
    his_grid: Option<String>,

    /// Lower decode frequency bound in Hz
    #[arg(short = 'L', long, help_heading = "Frequency")]
    low: Option<f64>,

    /// Upper decode frequency bound in Hz
    #[arg(short = 'H', long, help_heading = "Frequency")]
    high: Option<f64>,

    /// Receive/QSO frequency offset in Hz, used by AP and focused retry logic.
    #[arg(short = 'f', long, help_heading = "Frequency")]
    rx_frequency: Option<f64>,

    /// Enable JTDX SWL mode (both JTDX paths for profile=hybrid).
    /// The dx profile enables its own SWL listen pass automatically.
    #[arg(long, help_heading = "Decode")]
    swl: bool,

    /// Logical JTDX partitions (default 1); pass 0 for CPU-dependent automatic
    /// selection. Applies to both JTDX paths in Hybrid, not FFT threads.
    #[arg(long, value_parser = clap::value_parser!(u8).range(0..=24), help_heading = "Decode")]
    jtdx_threads: Option<u8>,

    /// Enable JTDX "decode again" deep mode (nagainfil): OSD ndeep=5 plus a
    /// focused nfqso+/-25 Hz window. Combine with --swl for max sensitivity.
    /// The dx profile enables nagain only for its own focused passes.
    #[arg(long, help_heading = "Decode")]
    nagain: bool,

    /// Enable the experimental weak-signal/interference branch (Hybrid only).
    #[arg(long, help_heading = "Decode")]
    hybrid_experiment: bool,
}

#[derive(Args)]
struct MonitorArgs {
    /// Input selector: listed index, unique full name, or the listed id:... selector.
    /// Omit this option to list input devices.
    #[arg(short = 'i', long, help_heading = "Input")]
    device: Option<String>,

    /// Input channel: mono (default, requests mono or uses channel 1), left,
    /// right, or mix (explicitly averages all channels).
    #[arg(long, default_value = "mono", help_heading = "Input")]
    channel: String,

    #[command(flatten, next_help_heading = "Decode context")]
    decode: DecodeArgs,

    /// Stop after this many 15-second slots. Omit to keep listening.
    #[arg(short = 'S', long, help_heading = "Input")]
    slots: Option<NonZeroUsize>,

    /// Send UDP decode reports in the compatible packet format.
    #[arg(short = 'u', long, help_heading = "Output")]
    udp: bool,

    /// UDP report destination host.
    #[arg(
        short = 'o',
        long,
        default_value = "127.0.0.1",
        help_heading = "Output"
    )]
    udp_host: String,

    /// UDP report destination port.
    #[arg(short = 'p', long, default_value_t = 2238, help_heading = "Output")]
    udp_port: u16,
}

#[derive(Args)]
struct FlexArgs {
    /// Discover FlexRadios on the LAN and list connected stations and active slices.
    #[arg(long, help_heading = "FlexRadio")]
    list: bool,

    /// FlexRadio IP address or hostname. Omit to auto-discover via UDP port 4992.
    #[arg(long, help_heading = "FlexRadio")]
    host: Option<String>,

    /// SmartSDR TCP API port.
    #[arg(long, default_value_t = DEFAULT_FLEX_PORT, help_heading = "FlexRadio")]
    port: u16,

    /// DAX RX channel (1..=8).
    #[arg(
        short = 'd',
        long,
        default_value_t = 1,
        value_parser = clap::value_parser!(u8).range(1..=8),
        help_heading = "FlexRadio"
    )]
    dax_channel: u8,

    /// MultiFlex station name, client UUID, or handle to bind to.
    #[arg(long, help_heading = "FlexRadio")]
    station: Option<String>,

    /// Standalone headless receive frequency in MHz (creates a temporary DIGU slice;
    /// omit to share the active SmartSDR GUI station via MultiFlex).
    #[arg(
        long,
        conflicts_with = "station",
        value_name = "MHZ",
        help_heading = "FlexRadio"
    )]
    freq: Option<f64>,

    /// Antenna port used with --freq.
    #[arg(long, default_value = "ANT1", help_heading = "FlexRadio")]
    ant: String,

    /// Input channel folding for stereo DAX packets: mono (default), left, right, or mix.
    #[arg(long, default_value = "mono", help_heading = "Input")]
    channel: String,

    /// Local UDP bind address for receiving VITA-49 DAX audio packets.
    #[arg(long, default_value = "0.0.0.0:0", help_heading = "FlexRadio")]
    udp_bind: String,

    #[command(flatten, next_help_heading = "Decode context")]
    decode: DecodeArgs,

    /// Stop after this many 15-second slots. Omit to keep listening.
    #[arg(short = 'S', long, help_heading = "Input")]
    slots: Option<NonZeroUsize>,

    /// Send UDP decode reports in the compatible packet format.
    #[arg(short = 'u', long, help_heading = "Output")]
    udp: bool,

    /// UDP report destination host.
    #[arg(
        short = 'o',
        long,
        default_value = "127.0.0.1",
        help_heading = "Output"
    )]
    udp_host: String,

    /// UDP report destination port.
    #[arg(short = 'p', long, default_value_t = 2238, help_heading = "Output")]
    udp_port: u16,
}

fn main() {
    if let Err(err) = run() {
        eprintln!("{err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let cli = Cli::parse();

    match cli.command {
        Command::File(args) => run_file(args),
        Command::Monitor(args) => run_monitor(args),
        Command::Flex(args) => run_flex(args),
        Command::License => stdout_result(output_cli::write_stdout(format_args!(
            "{}",
            ft8rs::about::notice(VERSION)
        ))),
    }
}

fn run_file(args: FileArgs) -> Result<(), String> {
    let start_time = match args.start_time {
        Some(value) => SlotTimestamp::parse(&value)?,
        None => infer_start_time_from_path(&args.input).ok_or_else(|| {
            format!(
                "could not infer start time from {}; pass --start-time YYMMDD_HHMMSS",
                args.input.display()
            )
        })?,
    };

    let config = stream_decode_config(&args.decode)?;

    let outputs = RefCell::new(Outputs::new(None)?);
    let result = decode_wav_file_streaming_tagged(
        &args.input,
        FileDecodeOptions { start_time, config },
        |timestamp, row| outputs.borrow_mut().on_decode(timestamp, row),
        |timestamp, count| outputs.borrow_mut().on_slot_complete(timestamp, count),
    );
    outputs.into_inner().finish(result)
}

fn stream_decode_config(args: &DecodeArgs) -> Result<StreamDecodeConfig, String> {
    // FFT threads/patience are no longer CLI-configurable; initialize the FFT
    // backend with its defaults (only the FFTW build honors non-default values).
    ft8rs::set_fft_threads(1)?;
    ft8rs::set_fft_patience(1)?;

    let mut config = StreamDecodeConfig {
        profile: DecodeProfile::parse(&args.profile)?,
        ..Default::default()
    };
    if let Some(value) = normalized_nonempty(&args.my_call) {
        config.mycall = Some(value);
    }
    if let Some(value) = normalized_nonempty(&args.my_grid) {
        config.mygrid = Some(value);
    }
    if let Some(value) = normalized_nonempty(&args.his_call) {
        config.hiscall = Some(value);
    }
    if let Some(value) = normalized_nonempty(&args.his_grid) {
        config.hisgrid = Some(value);
    }
    if let Some(low) = args.low {
        config.nfa = low;
    }
    if let Some(high) = args.high {
        config.nfb = high;
    }
    ft8rs::stream::validation::validate_frequency_range(config.nfa, config.nfb)?;
    config.nfqso = ft8rs::stream::validation::normalize_rx_frequency(
        args.rx_frequency.unwrap_or(config.nfqso),
        config.nfa,
        config.nfb,
    )?;
    config.swl = args.swl;
    if let Some(partitions) = args.jtdx_threads {
        config.jtdx_threads = usize::from(partitions);
    }
    config.nagain = args.nagain;
    if args.hybrid_experiment && config.profile != DecodeProfile::Hybrid {
        return Err("--hybrid-experiment requires --profile hybrid".to_string());
    }
    config.hybrid_experiment = args.hybrid_experiment;
    if config.profile == DecodeProfile::Dx && config.hiscall.is_none() {
        return Err("--profile dx requires --his-call CALL".to_string());
    }
    Ok(config)
}

fn normalized_nonempty(value: &Option<String>) -> Option<String> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.to_ascii_uppercase())
}

fn run_monitor(args: MonitorArgs) -> Result<(), String> {
    if args.device.is_none() {
        return stdout_result(run_monitor_ls());
    }

    let channel = InputChannel::parse(&args.channel).ok_or_else(|| {
        format!(
            "invalid --channel '{}': use mono, left, right, or mix",
            args.channel
        )
    })?;
    let udp = args.udp.then_some(UdpConfig {
        host: args.udp_host,
        port: args.udp_port,
    });
    let outputs = RefCell::new(Outputs::new(udp)?);
    let mut config = stream_decode_config(&args.decode)?;
    config.cooperative_realtime = true;
    if config.profile == DecodeProfile::Dx {
        config.dx_monitor_watchdog_ms = Some(DX_MONITOR_WATCHDOG_MS);
    }
    let result = decode_soundcard_streaming_tagged(
        SoundcardDecodeOptions {
            device: args.device,
            channel,
            config,
            max_slots: args.slots.map(NonZeroUsize::get),
        },
        |timestamp, row| outputs.borrow_mut().on_decode(timestamp, row),
        |timestamp, count| outputs.borrow_mut().on_slot_complete(timestamp, count),
    );
    outputs.into_inner().finish(result)
}

fn stdout_result(result: io::Result<()>) -> Result<(), String> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        other => other.map_err(|error| error.to_string()),
    }
}

fn run_monitor_ls() -> io::Result<()> {
    let devices = list_soundcards().map_err(io::Error::other)?;
    if devices.is_empty() {
        return output_cli::write_stdout(format_args!("No audio input devices found.\n"));
    }

    output_cli::write_stdout(format_args!(
        "{:<5} {:<12} {:<40} {:<10} Default input format\n",
        "Index", "Host", "Name", "Default"
    ))?;
    for device in devices {
        let default_mark = if device.is_default_input { "yes" } else { "-" };
        let format = format_soundcard_format(&device.input);

        output_cli::write_stdout(format_args!(
            "{:<5} {:<12} {:<40} {:<10} {}  id:{}\n",
            device.index, device.host, device.name, default_mark, format, device.id
        ))?;
    }

    Ok(())
}

fn run_flex(args: FlexArgs) -> Result<(), String> {
    if args.list {
        return stdout_result(run_flex_list(args.host.as_deref(), args.port));
    }

    let channel = InputChannel::parse(&args.channel).ok_or_else(|| {
        format!(
            "invalid --channel '{}': use mono, left, right, or mix",
            args.channel
        )
    })?;
    let udp = args.udp.then_some(UdpConfig {
        host: args.udp_host,
        port: args.udp_port,
    });
    let outputs = RefCell::new(Outputs::new(udp)?);
    let mut config = stream_decode_config(&args.decode)?;
    config.cooperative_realtime = true;
    if config.profile == DecodeProfile::Dx {
        config.dx_monitor_watchdog_ms = Some(DX_MONITOR_WATCHDOG_MS);
    }

    let result = decode_flexradio_streaming_tagged(
        FlexDecodeOptions {
            host: args.host,
            port: args.port,
            dax_channel: args.dax_channel,
            station: args.station,
            freq_mhz: args.freq,
            ant: args.ant,
            channel,
            udp_bind: args.udp_bind,
            config,
            max_slots: args.slots.map(NonZeroUsize::get),
        },
        |timestamp, row| outputs.borrow_mut().on_decode(timestamp, row),
        |timestamp, count| outputs.borrow_mut().on_slot_complete(timestamp, count),
    );
    outputs.into_inner().finish(result)
}

fn run_flex_list(host: Option<&str>, port: u16) -> io::Result<()> {
    if let Some(host) = host {
        let (clients, slices) = query_flexradio(host, port).map_err(io::Error::other)?;
        output_cli::write_stdout(format_args!("FlexRadio {host}:{port}
"))?;
        write_flex_details(&clients, &slices)?;
        return Ok(());
    }

    let radios = discover_flexradios(Duration::from_millis(2500)).map_err(io::Error::other)?;
    if radios.is_empty() {
        return output_cli::write_stdout(format_args!(
            "No FlexRadio discovered on UDP port {DEFAULT_FLEX_PORT}.
"
        ));
    }

    for radio in radios {
        output_cli::write_stdout(format_args!(
            "{} '{}' callsign={} serial={} version={} ip={}:{} status={}
",
            radio.model,
            radio.nickname,
            radio.callsign,
            radio.serial,
            radio.version,
            radio.ip,
            radio.port,
            radio.status
        ))?;
        match query_flexradio(&radio.ip, radio.port) {
            Ok((clients, slices)) => write_flex_details(&clients, &slices)?,
            Err(err) => output_cli::write_stdout(format_args!("  (query failed: {err})
"))?,
        }
    }
    Ok(())
}

fn write_flex_details(
    clients: &[ft8rs_engine::FlexClientInfo],
    slices: &[ft8rs_engine::FlexSliceInfo],
) -> io::Result<()> {
    if clients.is_empty() {
        output_cli::write_stdout(format_args!("  Stations: (none)
"))?;
    } else {
        for client in clients {
            output_cli::write_stdout(format_args!(
                "  Station: '{}' program={} handle={} client_id={}
",
                client.station, client.program, client.handle, client.client_id
            ))?;
        }
    }
    if slices.is_empty() {
        output_cli::write_stdout(format_args!("  Slices:   (none)
"))?;
    } else {
        for slice in slices {
            output_cli::write_stdout(format_args!(
                "  Slice {}: letter={} freq={} MHz mode={} dax={} owner={}
",
                slice.index,
                slice.letter,
                slice.freq_mhz,
                slice.mode,
                slice.dax,
                slice.client_handle
            ))?;
        }
    }
    Ok(())
}

fn format_soundcard_format(format: &SoundcardFormatInfo) -> String {
    format!(
        "{}ch/{}Hz/{}",
        format.channels, format.sample_rate, format.sample_format
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flex_cli_validates_arguments() {
        assert!(Cli::try_parse_from(["ft8rs-cli", "flex", "--list"]).is_ok());
        assert!(Cli::try_parse_from([
            "ft8rs-cli",
            "flex",
            "--host",
            "10.20.21.11",
            "--dax-channel",
            "1",
            "--slots",
            "2",
        ])
        .is_ok());
        assert!(
            Cli::try_parse_from(["ft8rs-cli", "flex", "--dax-channel", "0"]).is_err()
        );
        assert!(
            Cli::try_parse_from(["ft8rs-cli", "flex", "--dax-channel", "9"]).is_err()
        );
        assert!(Cli::try_parse_from(["ft8rs-cli", "flex", "--slots", "0"]).is_err());
        assert!(Cli::try_parse_from([
            "ft8rs-cli",
            "flex",
            "--freq",
            "14.074",
            "--station",
            "BY5HB-M2",
        ])
        .is_err());
    }

    #[test]
    fn monitor_rejects_zero_slots() {
        assert!(
            Cli::try_parse_from(["ft8rs-cli", "monitor", "--device", "0", "--slots", "0"]).is_err()
        );
        assert!(
            Cli::try_parse_from(["ft8rs-cli", "monitor", "--device", "0", "--slots", "1"]).is_ok()
        );
    }

    #[test]
    fn frequency_validation_includes_defaults_and_nonfinite_values() {
        for options in [
            vec!["--low", "5000"],
            vec!["--high", "100"],
            vec!["--low", "NaN"],
            vec!["--high", "inf"],
            vec!["--rx-frequency", "NaN"],
        ] {
            let mut argv = vec!["ft8rs-cli", "file", "input.wav"];
            argv.extend(options);
            let Command::File(args) = Cli::try_parse_from(argv).unwrap().command else {
                unreachable!()
            };
            assert!(stream_decode_config(&args.decode).is_err());
        }
        let Command::File(args) =
            Cli::try_parse_from(["ft8rs-cli", "file", "input.wav", "--low", "100"])
                .unwrap()
                .command
        else {
            unreachable!()
        };
        assert!(stream_decode_config(&args.decode).is_ok());
    }

    #[test]
    fn experiment_is_opt_in_and_hybrid_only() {
        for profile in ["wsjtx", "jtdx", "hybrid", "dx"] {
            let mut argv = vec!["ft8rs-cli", "file", "recording.wav", "--profile", profile];
            if profile == "dx" {
                argv.extend(["--his-call", "K1ABC"]);
            }
            let cli = Cli::try_parse_from(&argv).unwrap();
            let Command::File(args) = cli.command else {
                unreachable!()
            };
            assert!(
                !stream_decode_config(&args.decode)
                    .unwrap()
                    .hybrid_experiment
            );
            argv.push("--hybrid-experiment");
            let cli = Cli::try_parse_from(argv).unwrap();
            let Command::File(args) = cli.command else {
                unreachable!()
            };
            let config = stream_decode_config(&args.decode);
            if profile == "hybrid" {
                assert!(config.unwrap().hybrid_experiment);
            } else {
                assert!(config.is_err());
            }
        }
    }

    #[test]
    fn partition_default_and_explicit_auto_reach_the_decoder_config() {
        for profile in ["jtdx", "hybrid"] {
            for (option, expected) in [(None, 1), (Some("0"), 0), (Some("4"), 4)] {
                let mut argv = vec!["ft8rs-cli", "file", "recording.wav", "--profile", profile];
                if let Some(partitions) = option {
                    argv.extend(["--jtdx-threads", partitions]);
                }
                let cli = Cli::try_parse_from(argv).unwrap();
                let Command::File(args) = cli.command else {
                    unreachable!()
                };
                assert_eq!(
                    stream_decode_config(&args.decode).unwrap().jtdx_threads,
                    expected
                );
            }
        }
        assert!(Cli::try_parse_from([
            "ft8rs-cli",
            "file",
            "recording.wav",
            "--jtdx-threads",
            "25"
        ])
        .is_err());
    }

    #[test]
    fn recovery_is_enabled_without_public_disable_flags() {
        for command in ["file", "monitor"] {
            for (profile, experiment) in
                [("wsjtx-plus", false), ("hybrid", false), ("hybrid", true)]
            {
                let mut argv = vec!["ft8rs-cli", command, "--profile", profile];
                if command == "file" {
                    argv.push("input.wav");
                }
                if experiment {
                    argv.push("--hybrid-experiment");
                }
                let config = match Cli::try_parse_from(&argv).unwrap().command {
                    Command::File(args) => stream_decode_config(&args.decode),
                    Command::Monitor(args) => stream_decode_config(&args.decode),
                    _ => unreachable!(),
                }
                .unwrap();
                if matches!(profile, "wsjtx-plus" | "hybrid") {
                    assert!(config.wsjtx_plus_compatibility);
                    assert!(config.wsjtx_plus_candidate_retry);
                }
                if profile == "hybrid" {
                    assert!(config.hybrid_sic);
                    assert_eq!(config.hybrid_experiment, experiment);
                }
                for option in [
                    "--no-hybrid-sic",
                    "--no-wsjtx-plus-compatibility",
                    "--no-wsjtx-plus-candidate-retry",
                ] {
                    argv.push(option);
                    assert_eq!(
                        Cli::try_parse_from(&argv).err().unwrap().kind(),
                        clap::error::ErrorKind::UnknownArgument
                    );
                    argv.pop();
                }
            }
        }
    }
}
