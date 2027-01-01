use super::*;

fn cbr_config() -> RcConfig {
    RcConfig {
        width: 1280,
        height: 720,
        bitrate: 2_000_000,
        fps_num: 25,
        fps_den: 1,
        gop_len: 50,
        frame_rc: true,
        cbr: true,
        ..RcConfig::default()
    }
}

fn vbr_checkpoint_config() -> RcConfig {
    RcConfig {
        width: 640,
        height: 360,
        bitrate: 512_000,
        fps_num: 15,
        fps_den: 1,
        gop_len: 25,
        frame_rc: true,
        cbr: false,
        i_weight: 4,
        intra_qp_delta: -2,
        qp_min: 18,
        qp_max: 45,
        mb_rc: MbRcMode::Checkpoint,
        ..RcConfig::default()
    }
}

fn result(bits: u32, qp_sum_div2: u32, mb_count: u32, rlc_div4: u32, mad_under: u32) -> RcResult {
    RcResult {
        bits,
        qp_sum_div2,
        mb_count,
        rlc_div4,
        mad_under,
    }
}

#[test]
fn test_rc_defaults_match_reference() {
    let cfg = RcConfig::default();
    assert_eq!((cfg.width, cfg.height), (0, 0));
    assert_eq!(cfg.bitrate, 2_000_000);
    assert_eq!((cfg.fps_num, cfg.fps_den), (25, 1));
    assert_eq!(cfg.gop_len, 50);
    assert_eq!(cfg.bucket_size, 0);
    assert!(!cfg.frame_rc);
    assert!(!cfg.cbr);
    assert_eq!(cfg.i_weight, 6);
    assert_eq!(cfg.intra_qp_delta, -4);
    assert_eq!((cfg.fixed_i_qp, cfg.fixed_p_qp), (30, 30));
    assert_eq!((cfg.qp_min, cfg.qp_max), (20, 51));
    assert_eq!(cfg.mb_rc, MbRcMode::Mad);
    assert_eq!(cfg.mad_qp_delta, -2);
    assert_eq!(cfg.mad_threshold, 12);
    assert!(cfg.mad_adapt);
}

#[test]
fn test_rc_helpers_match_reference() {
    assert_eq!(log2_q8(0), 0);
    assert_eq!(log2_q8(1), 0);
    assert_eq!(log2_q8(2), 256);
    assert_eq!(log2_q8(4), 512);
    assert_eq!(log2_q8(8), 768);
    assert_eq!(log2_q8(1024), 2560);
    assert_eq!(log2_q8(4096), 3072);
    assert_eq!(log2_q8(3), 405);
    assert_eq!(log2_q8(5), 594);
    assert_eq!(log2_q8(1000), 2551);

    assert_eq!(dmv_penalty_1p(30), 64);
    assert_eq!(dmv_penalty_1p(36), 128);
    assert_eq!(dmv_penalty_1p(43), 287);
    assert_eq!(dmv_penalty_1p(51), 724);
    assert_eq!(dmv_penalty_4p(30), 62);
    assert_eq!(dmv_penalty_4p(43), 278);

    assert_eq!(skip_penalty(0), 38);
    assert_eq!(skip_penalty(30), 38);
    assert_eq!(skip_penalty(36), 26);
    assert_eq!(skip_penalty(43), 11);
    assert_eq!(skip_penalty(51), 11);

    assert_eq!(intra4x4_favor(0), 41);
    assert_eq!(intra4x4_favor(30), 41);
    assert_eq!(intra4x4_favor(36), 37);
    assert_eq!(intra4x4_favor(43), 32);
    assert_eq!(intra4x4_favor(51), 32);
}

#[test]
fn test_rc_rejects_invalid_configs() {
    let bad = [
        RcConfig {
            width: 0,
            ..cbr_config()
        },
        RcConfig {
            height: 0,
            ..cbr_config()
        },
        RcConfig {
            bitrate: 0,
            ..cbr_config()
        },
        RcConfig {
            fps_num: 0,
            ..cbr_config()
        },
        RcConfig {
            fps_den: 0,
            ..cbr_config()
        },
        RcConfig {
            gop_len: 0,
            ..cbr_config()
        },
        RcConfig {
            i_weight: 0,
            ..cbr_config()
        },
        RcConfig {
            qp_min: 40,
            qp_max: 39,
            ..cbr_config()
        },
        RcConfig {
            qp_max: 52,
            ..cbr_config()
        },
        RcConfig {
            fixed_i_qp: 52,
            ..cbr_config()
        },
        RcConfig {
            fixed_p_qp: 52,
            ..cbr_config()
        },
        RcConfig {
            mad_qp_delta: -9,
            ..cbr_config()
        },
        RcConfig {
            mad_qp_delta: 8,
            ..cbr_config()
        },
        RcConfig {
            mad_threshold: 64,
            ..cbr_config()
        },
    ];
    for cfg in bad {
        assert!(Rc::new(cfg).is_err());
    }
}

#[test]
fn test_rc_rejects_values_that_overflow_fixed_point() {
    let with_delta = |intra_qp_delta| RcConfig {
        intra_qp_delta,
        ..cbr_config()
    };
    for delta in [-51, 51] {
        let mut rc = Rc::new(with_delta(delta)).expect("in range");
        rc.before(true, &mut RcFrame::default());
    }
    for delta in [-52, 52, i32::MIN, i32::MAX] {
        assert!(Rc::new(with_delta(delta)).is_err(), "delta {delta}");
    }
    let huge_bucket = RcConfig {
        bucket_size: u32::MAX,
        ..cbr_config()
    };
    assert!(Rc::new(huge_bucket).is_err());
}

#[test]
fn test_rc_cbr_mad_trace_matches_reference() {
    let mut rc = Rc::new(cbr_config()).expect("valid config");
    assert_eq!(rc.mb_rows, 45);
    assert_eq!(rc.mb_total, 3600);
    assert_eq!(rc.bits_per_pic, 80000);
    assert_eq!(rc.bucket_size, 2000000);
    assert_eq!(rc.credit, 160000);
    assert_eq!(rc.skip_bits, 1800);
    assert_eq!(rc.seed_qp_q8, 9782);
    assert_eq!(rc.qp_hold_q8, 9782);
    assert_eq!(rc.bits_per_cw_q8, 1536);
    assert_eq!(rc.mad_threshold, 12);
    assert_eq!((rc.bucket, rc.gop_credit), (0, 0));
    assert_eq!(rc.cplx_q8, [0, 0]);
    assert_eq!(rc.have, [false, false]);

    let mut f = RcFrame::default();
    rc.before(true, &mut f);
    assert_eq!(f.qp, 34);
    assert_eq!(f.qp_min, 20);
    assert_eq!(f.qp_max, 51);
    assert_eq!(f.target_bits, 436362);
    assert_eq!(f.mad_qp_delta, -2);
    assert_eq!(f.mad_threshold, 12);
    assert_eq!(f.checkpoint_distance, 0);
    assert_eq!(f.checkpoint_target, [0; CHECKPOINTS]);
    assert_eq!(f.checkpoint_error, [0; ERRORS]);
    assert_eq!(f.checkpoint_delta_qp, [0; DELTAS]);
    rc.after(true, &result(300000, 57600, 3600, 18000, 100));
    assert_eq!(rc.bucket, -136362);
    assert_eq!(rc.gop_credit, 356362);
    assert_eq!(rc.qp_hold_q8, 9782);
    assert_eq!(rc.last_qp_q8, 8192);
    assert_eq!(rc.qp_bias_q8, 0);
    assert_eq!(rc.evidence_q8, 0);
    assert_eq!(rc.mad_threshold, 12);
    assert_eq!(rc.bits_per_cw_q8, 1536);
    assert_eq!(rc.cplx_q8, [0, 6022]);
    assert_eq!(rc.prev_bits, [0, 300000]);
    assert_eq!(rc.prev_qp_q8, [0, 8192]);
    assert_eq!(rc.target_bits, [0, 436362]);
    assert_eq!(rc.have, [false, true]);
    assert_eq!(rc.intra_hold, 1);
    assert!(!rc.quiet);

    rc.before(false, &mut f);
    assert_eq!(f.qp, 36);
    assert_eq!(f.target_bits, 84090);
    assert_eq!(f.mad_threshold, 12);
    rc.after(false, &result(50000, 54000, 3600, 8000, 600));
    assert_eq!(rc.bucket, -159089);
    assert_eq!(rc.gop_credit, 349089);
    assert_eq!(rc.qp_hold_q8, 9216);
    assert_eq!(rc.last_qp_q8, 7680);
    assert_eq!(rc.qp_bias_q8, -384);
    assert_eq!(rc.evidence_q8, 0);
    assert_eq!(rc.mad_threshold, 13);
    assert_eq!(rc.bits_per_cw_q8, 1252);
    assert_eq!(rc.cplx_q8, [0, 6022]);
    assert_eq!(rc.prev_bits, [50000, 300000]);
    assert_eq!(rc.prev_qp_q8, [7680, 8192]);
    assert_eq!(rc.target_bits, [84090, 436362]);
    assert_eq!(rc.have, [false, true]);
    assert_eq!(rc.intra_hold, 0);
    assert!(!rc.quiet);

    rc.before(false, &mut f);
    assert_eq!(f.qp, 37);
    assert_eq!(f.target_bits, 85984);
    assert_eq!(f.mad_threshold, 13);
    rc.after(false, &result(100000, 61200, 3600, 12000, 100));
    assert_eq!(rc.bucket, -131816);
    assert_eq!(rc.gop_credit, 341816);
    assert_eq!(rc.qp_hold_q8, 9216);
    assert_eq!(rc.last_qp_q8, 8704);
    assert_eq!(rc.qp_bias_q8, -480);
    assert_eq!(rc.evidence_q8, 0);
    assert_eq!(rc.mad_threshold, 14);
    assert_eq!(rc.bits_per_cw_q8, 1073);
    assert_eq!(rc.cplx_q8, [5702, 6022]);
    assert_eq!(rc.prev_bits, [100000, 300000]);
    assert_eq!(rc.prev_qp_q8, [8704, 8192]);
    assert_eq!(rc.target_bits, [85984, 436362]);
    assert_eq!(rc.have, [true, true]);
    assert_eq!(rc.intra_hold, 0);
    assert!(!rc.quiet);

    rc.before(false, &mut f);
    assert_eq!(f.qp, 37);
    assert_eq!(f.target_bits, 83711);
    assert_eq!(f.mad_threshold, 14);
    rc.after(false, &result(500, 36000, 3600, 20, 3000));
    assert_eq!(rc.bucket, -160000);
    assert_eq!(rc.gop_credit, 334543);
    assert_eq!(rc.qp_hold_q8, 9216);
    assert_eq!(rc.last_qp_q8, 5120);
    assert_eq!(rc.qp_bias_q8, -1448);
    assert_eq!(rc.evidence_q8, -120);
    assert_eq!(rc.mad_threshold, 13);
    assert_eq!(rc.bits_per_cw_q8, 1204);
    assert_eq!(rc.cplx_q8, [5702, 6022]);
    assert_eq!(rc.prev_bits, [500, 300000]);
    assert_eq!(rc.prev_qp_q8, [5120, 8192]);
    assert_eq!(rc.target_bits, [83711, 436362]);
    assert_eq!(rc.have, [true, true]);
    assert_eq!(rc.intra_hold, 0);
    assert!(rc.quiet);

    rc.before(false, &mut f);
    assert_eq!(f.qp, 41);
    assert_eq!(f.target_bits, 86060);
    assert_eq!(f.mad_threshold, 13);
    rc.after(false, &result(6000, 43200, 3600, 900, 2000));
    assert_eq!(rc.bucket, -160000);
    assert_eq!(rc.gop_credit, 327270);
    assert_eq!(rc.qp_hold_q8, 9216);
    assert_eq!(rc.last_qp_q8, 6144);
    assert_eq!(rc.qp_bias_q8, -2174);
    assert_eq!(rc.evidence_q8, -120);
    assert_eq!(rc.mad_threshold, 12);
    assert_eq!(rc.bits_per_cw_q8, 1010);
    assert_eq!(rc.cplx_q8, [5336, 6022]);
    assert_eq!(rc.prev_bits, [6000, 300000]);
    assert_eq!(rc.prev_qp_q8, [6144, 8192]);
    assert_eq!(rc.target_bits, [86060, 436362]);
    assert_eq!(rc.have, [true, true]);
    assert_eq!(rc.intra_hold, 0);
    assert!(!rc.quiet);

    rc.before(true, &mut f);
    assert_eq!(f.qp, 32);
    assert_eq!(f.target_bits, 449695);
    assert_eq!(f.mad_threshold, 12);
    rc.after(true, &result(200000, 57600, 3600, 15000, 100));
    assert_eq!(rc.bucket, -69092);
    assert_eq!(rc.gop_credit, 356362);
    assert_eq!(rc.qp_hold_q8, 9216);
    assert_eq!(rc.last_qp_q8, 8192);
    assert_eq!(rc.qp_bias_q8, -2174);
    assert_eq!(rc.evidence_q8, -120);
    assert_eq!(rc.mad_threshold, 12);
    assert_eq!(rc.bits_per_cw_q8, 1010);
    assert_eq!(rc.cplx_q8, [5336, 5948]);
    assert_eq!(rc.prev_bits, [6000, 200000]);
    assert_eq!(rc.prev_qp_q8, [6144, 8192]);
    assert_eq!(rc.target_bits, [86060, 449695]);
    assert_eq!(rc.have, [true, true]);
    assert_eq!(rc.intra_hold, 1);
    assert!(!rc.quiet);
}

fn assert_vbr_checkpoints(f: &RcFrame, targets: [u16; CHECKPOINTS], errors: [i16; ERRORS]) {
    assert_eq!(f.checkpoint_distance, 83);
    assert_eq!(f.checkpoint_target, targets);
    assert_eq!(f.checkpoint_error, errors);
    assert_eq!(f.checkpoint_delta_qp, [-3, -2, -1, 0, 1, 2, 3]);
}

#[test]
fn test_rc_vbr_checkpoint_trace_matches_reference() {
    let mut rc = Rc::new(vbr_checkpoint_config()).expect("valid config");
    assert_eq!(rc.mb_rows, 23);
    assert_eq!(rc.mb_total, 920);
    assert_eq!(rc.bits_per_pic, 34133);
    assert_eq!(rc.bucket_size, 512000);
    assert_eq!(rc.credit, 68266);
    assert_eq!(rc.skip_bits, 460);
    assert_eq!(rc.seed_qp_q8, 8594);
    assert_eq!(rc.qp_hold_q8, 8594);
    assert_eq!(rc.bits_per_cw_q8, 1536);

    let mut f = RcFrame::default();
    rc.before(true, &mut f);
    assert_eq!(f.qp, 31);
    assert_eq!(f.target_bits, 121900);
    assert_eq!((f.qp_min, f.qp_max), (18, 45));
    assert_eq!(f.mad_qp_delta, 0);
    assert_eq!(f.mad_threshold, 12);
    assert_vbr_checkpoints(
        &f,
        [57, 115, 173, 230, 288, 346, 403, 461, 519, 576],
        [-690, -460, -230, 230, 460, 690],
    );
    rc.after(true, &result(90000, 13800, 920, 5000, 50));
    assert_eq!(rc.bucket, -31900);
    assert_eq!(rc.gop_credit, 87767);
    assert_eq!(rc.qp_hold_q8, 8594);
    assert_eq!(rc.last_qp_q8, 7680);
    assert_eq!(rc.cplx_q8, [0, 5493]);
    assert_eq!(rc.prev_bits, [0, 90000]);
    assert_eq!(rc.prev_qp_q8, [0, 7680]);
    assert_eq!(rc.target_bits, [0, 121900]);
    assert_eq!(rc.have, [false, true]);
    assert_eq!(rc.intra_hold, 1);
    assert_eq!(rc.bits_per_cw_q8, 1536);

    rc.before(false, &mut f);
    assert_eq!(f.qp, 32);
    assert_eq!(f.target_bits, 35032);
    assert_vbr_checkpoints(
        &f,
        [16, 33, 49, 66, 82, 99, 115, 132, 149, 165],
        [-198, -132, -66, 66, 132, 198],
    );
    rc.after(false, &result(20000, 14720, 920, 1500, 100));
    assert_eq!(rc.bucket, -42375);
    assert_eq!(rc.gop_credit, 84109);
    assert_eq!(rc.qp_hold_q8, 8192);
    assert_eq!(rc.last_qp_q8, 8192);
    assert_eq!(rc.qp_bias_q8, 0);
    assert_eq!(rc.evidence_q8, 0);
    assert_eq!(rc.cplx_q8, [0, 5493]);
    assert_eq!(rc.prev_bits, [20000, 90000]);
    assert_eq!(rc.prev_qp_q8, [8192, 7680]);
    assert_eq!(rc.target_bits, [35032, 121900]);
    assert_eq!(rc.have, [false, true]);
    assert_eq!(rc.intra_hold, 0);
    assert_eq!(rc.bits_per_cw_q8, 1366);

    rc.before(false, &mut f);
    assert_eq!(f.qp, 32);
    assert_eq!(f.target_bits, 36528);
    assert_vbr_checkpoints(
        &f,
        [19, 38, 58, 77, 97, 116, 136, 155, 174, 194],
        [-231, -154, -77, 77, 154, 231],
    );
    rc.after(false, &result(30000, 16040, 920, 2500, 400));
    assert_eq!(rc.bucket, -42850);
    assert_eq!(rc.gop_credit, 80451);
    assert_eq!(rc.qp_hold_q8, 8192);
    assert_eq!(rc.last_qp_q8, 8926);
    assert_eq!(rc.qp_bias_q8, 183);
    assert_eq!(rc.evidence_q8, 0);
    assert_eq!(rc.cplx_q8, [5294, 5493]);
    assert_eq!(rc.prev_bits, [30000, 90000]);
    assert_eq!(rc.prev_qp_q8, [8926, 7680]);
    assert_eq!(rc.target_bits, [36528, 121900]);
    assert_eq!(rc.have, [true, true]);
    assert_eq!(rc.intra_hold, 0);
    assert_eq!(rc.bits_per_cw_q8, 1217);

    rc.before(false, &mut f);
    assert_eq!(f.qp, 31);
    assert_eq!(f.target_bits, 36596);
    assert_vbr_checkpoints(
        &f,
        [21, 43, 65, 87, 109, 131, 152, 174, 196, 218],
        [-261, -174, -87, 87, 174, 261],
    );
    rc.after(false, &result(15000, 12880, 920, 1000, 600));
    assert_eq!(rc.bucket, -58325);
    assert_eq!(rc.gop_credit, 76793);
    assert_eq!(rc.qp_hold_q8, 8192);
    assert_eq!(rc.last_qp_q8, 7168);
    assert_eq!(rc.qp_bias_q8, -54);
    assert_eq!(rc.evidence_q8, 292);
    assert_eq!(rc.cplx_q8, [5294, 5493]);
    assert_eq!(rc.prev_bits, [15000, 90000]);
    assert_eq!(rc.prev_qp_q8, [7168, 7680]);
    assert_eq!(rc.target_bits, [36596, 121900]);
    assert_eq!(rc.have, [true, true]);
    assert_eq!(rc.intra_hold, 0);
    assert_eq!(rc.bits_per_cw_q8, 1153);
    assert_eq!(rc.hold, 1);

    rc.before(true, &mut f);
    assert_eq!(f.qp, 30);
    assert_eq!(f.target_bits, 130232);
    assert_vbr_checkpoints(
        &f,
        [82, 164, 246, 328, 410, 492, 574, 657, 739, 821],
        [-984, -656, -328, 328, 656, 984],
    );
    rc.after(true, &result(70000, 13800, 920, 4000, 20));
    assert_eq!(rc.bucket, -33432);
    assert_eq!(rc.gop_credit, 87767);
    assert_eq!(rc.qp_hold_q8, 8192);
    assert_eq!(rc.last_qp_q8, 7680);
    assert_eq!(rc.qp_bias_q8, -54);
    assert_eq!(rc.evidence_q8, 292);
    assert_eq!(rc.cplx_q8, [5294, 5447]);
    assert_eq!(rc.prev_bits, [15000, 70000]);
    assert_eq!(rc.prev_qp_q8, [7168, 7680]);
    assert_eq!(rc.target_bits, [36596, 130232]);
    assert_eq!(rc.have, [true, true]);
    assert_eq!(rc.intra_hold, 1);
    assert_eq!(rc.bits_per_cw_q8, 1153);
    assert_eq!(rc.hold, 1);
}

#[test]
fn test_rc_after_ignores_empty_frame() {
    let mut rc = Rc::new(cbr_config()).expect("valid config");
    let mut f = RcFrame::default();
    rc.before(false, &mut f);
    let before = rc.clone();
    rc.after(false, &RcResult::default());
    assert_eq!(rc, before);
}

#[test]
fn test_rc_reconfigure_clamps_state() {
    let mut rc = Rc::new(cbr_config()).expect("valid config");
    let mut f = RcFrame::default();
    rc.before(true, &mut f);
    rc.after(true, &result(300000, 57600, 3600, 18000, 100));
    assert_eq!(rc.bucket, -136362);
    let mut cfg = cbr_config();
    cfg.qp_min = 40;
    cfg.qp_max = 45;
    cfg.bucket_size = 1000;
    rc.reconfigure(cfg).expect("valid config");
    assert_eq!(rc.bucket, -1000);
    assert_eq!(rc.qp_hold_q8, 10240);
    assert_eq!(rc.credit, 1000);
}
