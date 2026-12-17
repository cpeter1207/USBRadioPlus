# Changelog

## 0.1.0~alpha41 - Unreleased

- Carry independent timestamped native receive observations for direct callback ABI 8.
- Retain the published ABI 7 metadata prefix for independent existing SDK clients.

## 0.1.0~alpha40 - Unreleased

- Preserve the configured TX settle grace period through native radio setup and reload.
- Require radio alpha16 for physical PTT grace timing.

## 0.1.0~alpha39 - Unreleased

- Carry protected transmitter timing from the controller with direct callback ABI 7.
- Require radio alpha15 to preserve controller telemetry at its original rate after TX settle.
- Prepare actuator-free speaker stations with RX-only keyboard carrier and independent speaker routing.
- Apply USB carrier and tone polarity changes on the active stream while keeping missing input inactive.
- Offer project-owned code under GPL-2.0-or-later.

## 0.1.0~alpha38 - Unreleased

- Add independently sized station ownership and Asterisk station binding descriptors for typed physical radio reservations, live updates and rollback.
- Require radio core alpha14 for actuator-free speaker rendering.

## 0.1.0~alpha37 - Unreleased

- Add explicit physical station preparation to product SONAME 1. Use GPIO adapter alpha5 and radio alpha13 for the new capabilities.

## 0.1.0~alpha36 - Unreleased

- Add independent link-role preparation for metered peers on ports without a physical station.
- Add the independently sized ABI 1 typed station preparation descriptor to product SONAME 1.
- Resolve station, per-role processing, remote policy and peer graphs on the control owner before activation.
- Compare owned semantic settings and reuse native creation, update and rollback with prepared candidates.

## 0.1.0~alpha35 - 2026-11-12

- Add acknowledged native and Asterisk bindings for a final-programme permission fence.
- Suppress revoked post-DSP programme before delayed control-side retirement completes.
- Retain the borrowed fence through restart, physical replacement and rollback;
  require confirmed callback quiescence before changing its context or callback.
- Preserve independent CTCSS/DCS/PTT signaling and existing DSP/hardware owners.
- Keep controller source-age, receive-window scheduling and RF qualification separate.
- Require the released ABI3 ring alpha6 cohort with bounded metadata allocation.

## 0.1.0~alpha34 - 2026-11-10

- Report qualified conservative programme buffering for built-in link and TX graphs.
- Retain ordinary processing with unknown bounds for unqualified raw graphs or backends.
- Retire final TX history through the existing generation-bound update owners,
  with acknowledged native and Asterisk control and completed-render feedback.
- Preserve RX, signaling, hardware ownership and ordinary gain/start behavior.
- Keep receive-window scheduling and provider/radio acceptance with the controller.

## 0.1.0~alpha32 - 2026-11-07

- Preserve distinct same-span branch decisions when combining compiled copies.
- Cover unavailable inverted parallel CTCSS without changing runtime behavior.

## 0.1.0~alpha31 - 2026-11-07

- Add Earshot receive VAD with Off, Kerchunk filter, and On modes.
- Preserve speech onset in the existing PCM delay line and retain RF qualifiers.
- Default all three LUFS AGCs to a configurable 400 ms window, with 6 dB/s
  gain reduction and 2 dB/s gain increase. Keep the configurable 3000 ms maximum.
- Require matching radio ABI 5 and direct receive callback ABI 6.

## 0.1.0~alpha30 - 2026-11-06

- Share Peak Limiter across all three source chains; retain its fixed final position.
- Always meter integrated loudness and true peak after each chain, without an enable switch.
- Clock legacy Asterisk link silence with bounded channel timer/framehook integration.
- Retire CPU-saver bypass switches and require matching link-observation records.

## 0.1.0~alpha29 - 2026-11-06

- Replace RMS with LUFS in the AGC.
- Target -23 LUFS with BS.1770 metering in the existing FFmpeg graph.
- Use agc_target_lufs and agc_loudness_window_ms in shared profiles.
- Require the matching usbradioplus_agc_lufs effect for changed control units.

## 0.1.0~alpha26 - 2026-11-03

- Share local receive, incoming-link, and voice/telemetry processing with
  standalone controllers using the same profile settings and graph builders.
- Expose native 48 kHz F32 link processing and profile validation with inherited
  defaults and configuration warnings.
- Use native station request ABI 3. Keep shared-product descriptor ABI 1 and
  SONAME 1, with new sized descriptor-tail operations for native consumers.
- Preserve raw graphs for unconfigured roles and keep disabled receive muted.
  ASL3 channel configuration and processing behavior are unchanged.

## 0.1.0~alpha25 - 2026-10-22

- Initialize explicitly configured native capture and transmitter hardware
  gains before audio starts, including subsequent stop/start cycles.
- Preserve omitted controls and unrelated mixer settings; retain the ASL3
  channel's existing startup calibration and optional EEPROM tuning.
- Require native station request ABI 2 and matching rpt_advanced alpha16
  consumers; keep the shared-product descriptor and SONAME unchanged.

## 0.1.0~alpha24 - 2026-10-19

- Expose spare CM119 and configured parallel-port GPIO through the shared
  radio product, with reserved-pin protection and cached input status.
- Apply configured safe output levels when site ownership ends or hardware
  recovers, and reject commands from retired owners.
- Require GPIO adapter alpha4 or newer.

## 0.1.0~alpha23 - 2026-10-09

- Package the shared radio product independently of its Asterisk adapter so
  the standalone controller and channel driver use the same radio processing.
- Use the released PCM-ring ABI 3 and sample-rate adapter ABI 2.
- Preserve audio and PTT during live processing adjustments, bind advanced
  peers to the shared link graph, and expose independent CTCSS control.
- Correct ring integration tests for converter startup behavior and remove
  stale native-parrot documentation and install references.

## 0.1.0~alpha22 - 2026-09-23

- Add independently configurable per-radio PortAudio input and output buffer
  cushions. Both default to zero; UCI80's playback cushion remains an operator
  setting.

## 0.1.0~alpha20 - 2026-09-21

- Match the ASL3 voice-frame contract by treating the advisory sample count as
  non-authoritative while retaining strict PCM payload validation.

## 0.1.0~alpha19 - 2026-09-19

- Move radio, audio, hardware, configuration, and tuning behavior into Rust
  behind the minimal Asterisk C boundary. Use the released versioned provider
  shared objects without vendoring or static linking their implementations.
- Remove driver-native software local repeat. Silently ignore
  the retired `duplexmode` and `duplex_local_repeat_mode` selectors; keep
  hardware local repeat at its configured level. Preserve app_rpt audio and
  legacy echo, native DSP, signaling, and the separate RadioPlusAdvanced
  transport.
- Migrate the FFmpeg-hosted RMS gain rider to Rust without changing its LADSPA
  identity, controls, gain law, or audio output. Retain the former C algorithm
  only as a test reference, not a production implementation.

## 0.1.0~alpha18 - 2026-09-13

- Preserve the tested native-audio milestone with one PortAudio/ALSA and GPIO
  hardware backend. Remove the compile-time and runtime dependency on
  `res_usbradio` while retaining both `app_rpt` and `app_rpt_advanced` interfaces.
- Use versioned dynamic radio-core, FFmpeg, GPIO, PortAudio, sample-rate, and
  PCM-ring libraries. Keep the signed-16 compatibility ring and floating-point
  capture ring on their respective published ABIs.
- Include the tested independent capture/playback callbacks, native receive
  qualification, calibration-preserving conversion, and post-limiter controls.
- Consolidate the legacy and modern Debian variants into `usbradioplus`, with
  the same artifact checked against the supported ASL runtimes. Existing radio
  configuration is preserved on installation.
- Expand regression tests and release checks without changing the milestone's
  audio processing, gain settings, or callback timing policy.

## 0.1.0~alpha17 - 2026-09-11

- Split the receiver de-emphasis and transmitter pre-emphasis corners into
  independent `hardware_deemphasis_corner_hz` and
  `hardware_preemphasis_corner_hz` settings. Both default to 300 Hz and accept
  exact values through 500 Hz. Replace the retired
  `hardware_emphasis_corner_hz` setting with both settings when upgrading.
- Separate fast push checks from the full pull-request quality gate. Releases
  now validate artifacts from a previously validated main revision.

## 0.1.0~alpha16 - 2026-09-11

- Use the released, versioned rate-adjusting PCM ring shared object.
- Verify the modern channel package against the matching official ASL3 runtime.
- Keep automated validation and packages on Debian 13; Debian 12 packages are manual-only.

- Replace inherited radio-signaling options with clean-slate `[receive]`,
  `[transmit]`, `[ctcss]`, and `[dcs]` sections. Each direction now selects
  exactly one of carrier, CTCSS, or DCS signaling.
- Add native DCS encode, decode, independent peak-level control, and
  end-of-transmission code support. CTCSS and DCS modulation use separate peak
  dBFS controls; CTCSS decoder gain is a separate relative-dB control.
- Update the unified tuner, samples, and manuals for the new signaling
  sections. Earlier signaling option names are not retained.
- Use the lock-free sample-at-a-time program ring continuously, with its
  110 ms occupancy target used only for clock recovery and bounded smooth
  concealment for a temporary source shortfall.
- Keep native carrier, CTCSS, and DCS callback processing out of Asterisk's
  logging, locking, allocation, and file-I/O control plane.

## 0.1.0~alpha15 - 2026-09-07

- Replace audio queues with lock-free sample rings.
- Add exhaustive queue boundary and recovery coverage.
- Document lock-free queue APIs for generated reference material.

## 0.1.0~alpha14 - 2026-09-07

- Replace audio queues with lock-free sample rings.
- Add exhaustive queue boundary and recovery coverage.
- Document lock-free queue APIs for generated reference material.

## 0.1.0~alpha13 - 2026-09-06

Fix uninitialized hardware and audio snapshots for missing profiles, preventing intermittent CTCSS parsing crashes. Correct AGC dependency tests for the modern-ASL package variant. Includes alpha12 audio and tuner improvements. Debian builds now install the required LADSPA headers.

## 0.1.0~alpha12 - 2026-09-06

Continuous audio I/O and improved transmit FIFO recovery; gated RMS AGC and configurable single-/three-band compression and limiting; continuous Micor squelch; tuner echo, stage-order and defaults fixes; independent transmit pre-emphasis with obsolete compatibility limiter controls removed. Configuration migration is required for renamed pre-emphasis and revised dynamics controls.

- Replace AGC with a gated RMS speech gain rider in the shared FFmpeg graph.
  Add detector filtering, independent dB-per-second gain rates, activity hold,
  hysteresis, and a target deadband without lookahead or added audio buffering.
- Update AGC tuning controls and documentation; remove obsolete floor,
  attack/release, and idle-reset controls. The new default target is -24 dBFS RMS.

## 0.1.0~alpha11 - 2026-09-05

- Fix a processing-scanner lock-order inversion that could deadlock app_rpt and RadioPlus CLI commands on an active node.- Add regression coverage that prevents Asterisk channel lookup while the processing settings lock is held.

## 0.1.0~alpha10 - 2026-09-05

- Consolidate channel, hardware, and processing settings in `usbradioplus.conf`.- Replace the two tuning programs with the unified `usbradioplus-tune` utility.- Remove inherited chan_usbradio compatibility fallbacks and obsolete configuration paths.- Expand validation and coverage for the clean-break configuration model.

## 0.1.0~alpha9 - 2026-09-04

- Replaces the remaining XPMR dependencies with native radio signaling, CTCSS, squelch, hardware control, and 48 kHz audio handling.
- Expands the processing configuration and accessible tuning utility with unified hardware, duplex, Asterisk, diagnostics, calibration, equalizer, de-esser, and multiband-limiter controls.
- Improves duplex-3 PTT behavior, native echo routing, DTMF muting, transmit FIFO recovery, filter behavior, fresh-install defaults, and CM119 calibration.
- Builds shared sources as linked objects and accelerates the required Debian 12/13 amd64/arm64 quality, coverage, package, and container verification.
- Publishes updated Debian packages, release archive, documentation, Doxygen output, and clean/install-test container images.

## 0.1.0~alpha8 - 2026-09-01

## 0.1.0~alpha7 - 2026-09-01

Fixes elastic transmit FIFO startup and recovery so short telemetry is preserved, buffered audio drains before PTT release, and independent app_rpt and CM119 clocks retain the full safety margin without audible dropouts.

## 0.1.0~alpha6 - 2026-09-01

Normalizes de-esser maximum-reduction behavior across the FFmpeg versions shipped by Debian 12 and Debian 13. Includes the equalizer and de-esser processing, tuner, documentation, validation, and performance coverage introduced in alpha5.

## 0.1.0~alpha5 - 2026-09-01

Adds configurable three-band equalization and split-band de-essing to local receive, linked audio, and voice/telemetry processing. Both stages are reorderable, strictly validated, documented, and exposed through the processing tuner, with signal-response, graph-permutation, performance, and compatibility coverage.

## 0.1.0~alpha4 - 2026-09-01

Improves local receive filtering. The PL notch now follows only the currently decoded CTCSS tone, uses a 5 Hz higher-order response, and provides at least 50 dB rejection at the TIA-603 +/-0.5% tolerance edges; obsolete comb mode is removed. Adds a configurable 20-5000 Hz brick-wall receive band-pass immediately after squelch gating and before PL filtering, with matching tuner controls, documentation, strict validation, regression tests, and real-time performance coverage.

## 0.1.0~alpha3 - 2026-08-31

Corrects local PL-filter ordering and mode handling; consolidates transmitter filtering into one final brick-wall band-pass with explicit processing settings and legacy txhpf/txlpf fallback; removes redundant link and transmitter high-pass stages; expands tune controls, documentation, installer validation, and regression coverage.

- Corrects local PL filtering so high-pass, notch, and comb modes run after
  receiver qualification and before RNNoise and dynamics.
- Uses one final transmitter brick-wall band-pass; `txhpf` sets its low edge
  and `txlpf` sets its high edge when processing-file cutoffs are absent.
- Removes the separate link and transmitter voice high-pass stages and their
  configuration options.
- Makes explicit transmitter-tail filter settings authoritative even when
  voice/telemetry dynamics are disabled.
- Expands processing-tuner filter controls, examples, manual pages, strict
  validation, and regression coverage.
- Adds a strictly validated bootstrap installer that detects supported Debian,
  architecture, and ASL3 combinations and installs the matching signed package.
- Verifies the repository key, package origin, architecture, exact ASL runtime
  dependency, and simulated APT transaction before installation.

## 0.1.0~alpha2 - 2026-08-31

- Supports both ASL 22.9/app_rpt 3.9 OSS/libusb-0.1 and ASL 22.10/app_rpt 3.10 shared-device/PortAudio/libusb-1.0 host interfaces.
- Automatically selects the matching source port from the installed ASL development headers.
- Publishes generation-tagged Debian packages with an exact ASL runtime dependency so incompatible modules cannot be installed.
- Retains the same native USBRadioPlus DSP, radio signaling, configuration, and tuning utilities on both host interfaces.
- Adds strict dual-generation builds, package validation, archive checks, and regression tests.

## 0.1.0~alpha1 - 2026-08-31

- Initial USBRadioPlus alpha release.
- Provides a drop-in chan_usbradio replacement with configurable native audio filtering and dynamics processing.
- Includes configuration examples, manual pages, accessible tuning utilities, build/install tooling, and hardware-independent automated tests.
- Intended for controlled alpha testing on ASL3; review the documentation and back up node configuration before activation.

- Initial public development release.
