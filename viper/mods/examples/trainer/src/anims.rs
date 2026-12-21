//! Animations page: plays GTA VI clips on the player through `PLAY_ENTITY_SCRIPTED_ANIM` (GTA VI
//! has no `TASK_PLAY_ANIM`). The dictionary is streamed by VIper (`request_asset`), then the clip is
//! started and `IS_ENTITY_PLAYING_ANIM` reads back whether the game runs it. "Loop" starts it again
//! whenever it ends. Every step is logged (`anim:` lines).
//!
//! Only the game's own clips (2026-11-29, user: the ported emotes and the ported twerk are off the
//! official menu). Each dictionary and clip below was checked with SixNG `clips` against the original
//! anim.rpf. Where the game has a woman's version, it plays when the player is a woman (the ped wears
//! a female body skin, `clothing_data::PLAIN_UPPER_F` / `NIPPLE_SKINS`).

use alloc::boxed::Box;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use core::cell::RefCell;

use viper::appearance::Outfit;
use viper::commands::{self, PlayAnimParams};
use viper::{Asset, Flow, Game};

use crate::logic::joaat;

pub struct Clip {
    pub label: &'static str,
    pub dict: &'static str,
    pub clip: &'static str,
    /// The woman's version (`""` when the game has none: the man's plays).
    pub fdict: &'static str,
    pub fclip: &'static str,
    pub note: &'static str,
    /// How long the dance lasts in ms, for a ported emote written into the start of a longer host clip
    /// (0: play the whole clip). At that point it stops, or starts again when Loop is on.
    pub len_ms: u64,
}

/// A scenario clip (`base`) with a man's and a woman's dictionary.
macro_rules! scenario {
    ($label:expr, $m:expr, $f:expr, $note:expr) => {
        Clip { label: $label, dict: concat!("ambient@scenarios@", $m), clip: "base", fdict: concat!("ambient@scenarios@", $f), fclip: "base", note: $note, len_ms: 0 }
    };
    ($label:expr, $m:expr, $note:expr) => {
        Clip { label: $label, dict: concat!("ambient@scenarios@", $m), clip: "base", fdict: "", fclip: "", note: $note, len_ms: 0 }
    };
}

/// The first PORTED clips are the Marketplace's Fortnite Emotes Pack (written into anim.rpf by the launcher; without
/// it those rows would play the host clips), listed only while the pack is installed (2026-12-07).
pub const PORTED: usize = 6;
static SHOW_PORTED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Whether the Animations page lists the ported emotes (set when the page opens).
pub fn show_ported(on: bool) {
    SHOW_PORTED.store(on, core::sync::atomic::Ordering::Relaxed);
}

/// The CLIPS index of the page's first row.
pub fn first() -> usize {
    if SHOW_PORTED.load(core::sync::atomic::Ordering::Relaxed) { 0 } else { PORTED }
}

pub const CLIPS: &[Clip] = &[
    // The one ported emote (user, 2026-11-29): Fortnite "Take the L" (victorch4@multiskill@fortnite_anim /
    // take_the_l, a 0.83 s loop), retargeted onto Jason's rig and written into the three layers of Jason's
    // EDM dance clip (body, fingers, head: biped_q5@biped@0@30_0 / _3 / _2; anim.rpf hash_1cc0ef4e6a2d1026
    // row 46, tools\asset-port\work\anim\calib). Those clips are authored for the `biped` reference
    // skeleton, which the game adapts to every character. The first host (the strip-club stage dance) is a
    // `female` clip: the game adapted the emote from the wrong skeleton and the arm landed off.
    // Only the asset-port package has it; in an original anim.rpf this row plays Jason's EDM dance.
    Clip {
        label: "Take the L",
        dict: "gameplay@locomotion@male_character@jason@special@dance@edm@relationship@with_lucia@style_a@loop",
        clip: "jason_0_loop_lf",
        fdict: "",
        fclip: "",
        note: "Fortnite's Take the L, ported from GTA V. A 5.8 s loop (turn Loop on to keep it going).",
        len_ms: 0,
    },
    // Billy Bounce (FiveM custom@billybounce, 14.1 s; sped up 1.3x to 10.9 s, user 2026-11-29), retargeted onto Jason's rig and written into the
    // first 16.5 s window of the tai chi group's male animation (scripted@...@tai_chi@4g,
    // biped_q8@biped@0@30_3, anim.rpf hash_4e142bb4a892ada0 row 569; fingers held relaxed and the rest of
    // that animation held still so it fits in place; tools\asset-port\work\anim\hosts-biped).
    // Only the asset-port package has it; in an original anim.rpf this row plays a tai chi idle.
    Clip {
        label: "Billy Bounce",
        dict: "scripted@non_interactive_events@group@workouts@tai_chi@4g",
        clip: "idle_01_taichi_ped_00",
        fdict: "",
        fclip: "",
        note: "Billy Bounce, ported from a FiveM emote, played 1.3x faster than the FiveM clip. 11 s (turn Loop on to repeat).",
        len_ms: 10_867,
    },
    // Twerk: Twerking #3 of the Deado animation pack (FiveM, divined@drillb2@new / twerkmocap2, 30.4 s;
    // user, 2026-11-29: keep only this one of the three, named Twerk), retargeted like Billy Bounce and
    // written into the start of the male 115 s tai chi workout animation (biped_q8@biped@0@30_0, the rest
    // held still; anim.rpf hash_4e142bb4a892ada0 row 569). `len_ms` ends it with the dance.
    Clip {
        label: "Twerk",
        dict: "scripted@non_interactive_events@group@workouts@tai_chi@4g",
        clip: "action_tai_chi_4g_ped_00",
        fdict: "",
        fclip: "",
        note: "Twerk, ported from a FiveM emote (Deado pack). 30 s (turn Loop on to repeat).",
        len_ms: 30_366,
    },
    // Fortnite's Flippin' Sexy, Flippin' Incredible and Behold (victorch4@multiskill@fortnite_anim:
    // flippin_sexy, flippin_incredible, behold; user, 2026-11-29), retargeted like Billy Bounce and
    // written into windows of the male tai chi animations (anim.rpf hash_4e142bb4a892ada0 row 569):
    // Flippin' Sexy at 31.27 s of biped_q8@biped@0@30_3 (exit_taichi_ped_01, after Billy Bounce),
    // Flippin' Incredible at 0 s and Behold at 16.53 s of biped_q8@biped@0@30_4 (idle_01_taichi_ped_01,
    // idle_02_taichi_ped_00). Fingers stored a little coarser than the body so they fit.
    Clip {
        label: "Flippin' Sexy",
        dict: "scripted@non_interactive_events@group@workouts@tai_chi@4g",
        clip: "exit_taichi_ped_01",
        fdict: "",
        fclip: "",
        note: "Fortnite's Flippin' Sexy, ported from GTA V. 3.5 s (turn Loop on to repeat).",
        len_ms: 3_533,
    },
    Clip {
        label: "Flippin' Incredible",
        dict: "scripted@non_interactive_events@group@workouts@tai_chi@4g",
        clip: "idle_01_taichi_ped_01",
        fdict: "",
        fclip: "",
        note: "Fortnite's Flippin' Incredible, ported from GTA V. 7 s (turn Loop on to repeat).",
        len_ms: 7_033,
    },
    Clip {
        label: "Behold",
        dict: "scripted@non_interactive_events@group@workouts@tai_chi@4g",
        clip: "idle_02_taichi_ped_00",
        fdict: "",
        fclip: "",
        note: "Fortnite's Behold, ported from GTA V. 11 s (turn Loop on to repeat).",
        len_ms: 10_900,
    },
    Clip {
        label: "Dance (EDM)",
        dict: "gameplay@locomotion@male_character@jason@special@dance@edm@relationship@with_lucia@style_a@loop",
        clip: "jason_0_loop_lf",
        fdict: "gameplay@locomotion@male_character@jason@special@dance@edm@relationship@with_lucia@style_a@loop",
        fclip: "lucia_0_loop_lf",
        note: "Jason and Lucia's club dance.",
        len_ms: 0,
    },
    scenario!("Dance (rock)", "stand@dance@rock@sexy@high@male_a@average@base", "stand@dance@rock@sexy@high@female_a@average@base", "A club dance to rock."),
    scenario!("Dance (techno, hands up)", "stand@dance@techno@handsinair@max@male_a@average@base", "stand@dance@techno@handsinair@max@female_a@average@base", "Hands in the air."),
    scenario!("Dance (latin)", "stand@dance@latin@sexy@high@male_a@average@base", "stand@dance@latin@sexy@high@female_a@average@base", "A latin dance."),
    scenario!("Dance (hip-hop)", "stand@dance@hiphop@sexy@low@male_a@average@base", "stand@dance@hiphop@sexy@low@female_a@average@base", "A slow hip-hop groove."),
    scenario!("Dance (cringe)", "stand@dance@techno@cringe@max@male_a@average@base", "The worst dancer in the club."),
    scenario!("Dance (dancer, waiting)", "stand@dance@sexy@waiting@dancer@female_a@average@base", "A club dancer between sets."),
    Clip { label: "Bar lean dance", dict: "ambient@scenarios@lean@bar@front@dance@rock@med@male_a@average@base", clip: "base", fdict: "", fclip: "", note: "Leaning on the bar, dancing.", len_ms: 0 },
    scenario!("Cheer", "stand@cheer@male_a@average@base", "stand@cheer@female_a@average@base", "Cheering someone on."),
    scenario!("Push-ups", "kneel@pushups@ground@male_a@average@base", "Push-ups on the ground."),
    scenario!("Sit-ups", "lying@ground@situps@male_a@average@base", "lying@ground@situps@female_a@average@base", "Sit-ups on the ground."),
    scenario!("Yoga", "sit@ground@yoga@male_a@average@base", "sit@ground@yoga@female_a@average@base", "Yoga on the ground."),
    scenario!("Stretch", "stand@stretch@arms@male_a@average@base", "stand@stretch@female_a@average@base", "A stretch."),
    scenario!("Selfie", "stand@mirror@selfie@male_a@average@base", "stand@mirror@selfie@female_a@average@base", "Posing for a mirror selfie."),
    scenario!("Smoke", "stand@smoke@male_a@average@base", "stand@smoke@female_a@average@base", "Standing for a smoke (no cigarette prop)."),
    Clip { label: "Idle fidget", dict: "gameplay@locomotion@male_character@jason@normal@standing@idle_var@stance_neutral", clip: "idle_var03", fdict: "", fclip: "", note: "One of Jason's standing fidgets.", len_ms: 0 },
];

/// How long to wait for a dictionary to stream in.
const LOAD_TIMEOUT_MS: u64 = 10_000;

pub struct AnimState {
    pub status: String,
    pub version: u32,
    pub looping: bool,
    /// The clip that should be playing (index into [`CLIPS`]).
    pub current: Option<usize>,
    /// The dictionary and clip it plays (the man's or the woman's version).
    using: (&'static str, &'static str),
    /// Bumped on every new request, so old timers stop.
    generation: u32,
    /// The parameter object handed to the game; kept alive while a clip may play.
    params: Box<PlayAnimParams>,
}

pub type Shared = Rc<RefCell<AnimState>>;

impl Default for AnimState {
    fn default() -> Self {
        Self {
            status: String::new(),
            version: 0,
            looping: false,
            current: None,
            using: ("", ""),
            generation: 0,
            params: Box::new(PlayAnimParams::new(0, 0)),
        }
    }
}

fn say(st: &Shared, text: String) {
    viper::log!("anim: {text}");
    let mut s = st.borrow_mut();
    s.status = text;
    s.version = s.version.wrapping_add(1);
}

/// Whether the player is a woman: wears a female body skin.
fn player_is_female(g: &Game<'_>) -> bool {
    use crate::clothing_data::{NIPPLE_SKINS, PLAIN_UPPER_F};
    let Ok(me) = g.player() else { return false };
    let Ok(o) = Outfit::of(g, &me) else { return false };
    let female = o.items(g).iter().any(|i| PLAIN_UPPER_F.binary_search(&i.hash).is_ok() || NIPPLE_SKINS.binary_search(&i.hash).is_ok());
    o.release(g);
    female
}

fn start(g: &Game<'_>, st: &Shared) {
    let (dict, clip) = st.borrow().using;
    let me = commands::player_ped(g);
    {
        let mut s = st.borrow_mut();
        *s.params = PlayAnimParams::new(joaat(dict), joaat(clip));
        let p: &PlayAnimParams = &s.params;
        commands::play_entity_scripted_anim(g, me, p);
    }
    viper::log!("anim: PLAY_ENTITY_SCRIPTED_ANIM {dict} / {clip} ({:#010x} / {:#010x})", joaat(dict), joaat(clip));
}

/// Plays clip `i` on the player: stream its dictionary, start it, read it back.
pub fn play(g: &Game<'_>, st: &Shared, i: usize) {
    let c = &CLIPS[i];
    let using = if !c.fdict.is_empty() && player_is_female(g) { (c.fdict, c.fclip) } else { (c.dict, c.clip) };
    let gen = {
        let mut s = st.borrow_mut();
        s.generation = s.generation.wrapping_add(1);
        s.current = Some(i);
        s.using = using;
        s.generation
    };
    let asset = Asset::anim_dict(using.0);
    match g.request_asset(asset) {
        Err(e) => {
            st.borrow_mut().current = None;
            say(st, format!("{}: dictionary not found ({e})", c.label));
            return;
        }
        Ok(_) => say(st, format!("{}: loading…", c.label)),
    }
    let st2 = st.clone();
    let since = g.now_ms();
    let mut started_at: Option<u64> = None;
    let mut checked = false;
    let mut mapped = false;
    // whether this play is the clip's first this session (only that one is traced)
    let mut trace_ok: Option<bool> = None;
    // set once the dance's length (`len_ms`) has passed and the clip was told to stop
    let mut cut = false;
    // starts repeated because the game didn't report the clip playing (see below)
    let mut retries = 0u32;
    g.every(100, move |g| {
        if st2.borrow().generation != gen {
            return Ok(Flow::Stop);
        }
        let now = g.now_ms();
        let Some(at) = started_at else {
            match g.is_asset_loaded(asset) {
                Ok(true) => {
                    start(g, &st2);
                    started_at = Some(now);
                }
                _ if now - since > LOAD_TIMEOUT_MS => {
                    st2.borrow_mut().current = None;
                    say(&st2, format!("{}: the dictionary didn't load in 10 s", CLIPS[i].label));
                    return Ok(Flow::Stop);
                }
                _ => {}
            }
            return Ok(Flow::Continue);
        };
        let me = commands::player_ped(g);
        let first = *trace_ok.get_or_insert_with(|| {
            let bit = 1u64 << (i % 64);
            TRACED_CLIPS.fetch_or(bit, core::sync::atomic::Ordering::Relaxed) & bit == 0
        });
        if first && (TRACE_ALL || CLIPS[i].label == TRACED) {
            if !mapped {
                viper::log!("anim-trace: clip {} ({} / {})", CLIPS[i].label, using.0, using.1);
            }
            trace(g, me, now - at, &mut mapped);
        }
        let playing = commands::is_entity_playing_anim(g, me, joaat(using.0), joaat(using.1));
        let len = CLIPS[i].len_ms;
        if len > 0 && !cut && now - at >= len {
            // the dance is over (the host clip holds still after it): stop, then the code below
            // starts it again (Loop) or ends, once the game reports it stopped
            cut = true;
            commands::stop_anim_task(g, me, joaat(using.0), joaat(using.1), 0.125);
            viper::log!("anim: {} reached its {len} ms", CLIPS[i].label);
            return Ok(Flow::Continue);
        }
        if !checked && now - at >= 600 {
            if !playing && retries < 2 {
                // the first start after a dictionary streams in sometimes doesn't take (2026-11-29:
                // Twerk and Take the L each once); start it again instead of giving up
                retries += 1;
                viper::log!("anim: {} didn't start, trying again ({retries})", CLIPS[i].label);
                start(g, &st2);
                started_at = Some(now);
                return Ok(Flow::Continue);
            }
            checked = true;
            say(&st2, if playing {
                format!("OK: playing {}", CLIPS[i].label)
            } else {
                format!("{}: started, but the game reports it isn't playing", CLIPS[i].label)
            });
        }
        if checked && !playing {
            if st2.borrow().looping {
                start(g, &st2);
                started_at = Some(now);
                checked = false;
                cut = false;
                return Ok(Flow::Continue);
            }
            viper::log!("anim: {} ended", CLIPS[i].label);
            st2.borrow_mut().current = None;
            return Ok(Flow::Stop);
        }
        Ok(Flow::Continue)
    });
}

/// The clip the bone tracer follows (the ported emote, being fixed: 2026-11-29).
const TRACED: &str = "Take the L";
/// Trace every clip (Jason's own clips calibrate the skeleton the game animates: 2026-11-29).
const TRACE_ALL: bool = true;
/// The clips traced this session (bit i = CLIPS[i]): a clip is traced on its first play only (2026-12-02: a
/// looping emote left on for 5 hours was traced every loop).
static TRACED_CLIPS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
/// How long after the clip starts the tracer logs, in ms.
const TRACE_MS: u64 = 4_000;
/// Jason's skeleton bones (SixNG `jason.glb`), looked up in game by name: the tracer asks the game
/// for each bone's index (`GET_ENTITY_BONE_INDEX_BY_NAME`, joaat of the name) and logs its world
/// position (`GET_WORLD_POSITION_OF_ENTITY_BONE`) every 100 ms.
const TRACE_BONES: &[&str] = &[
    "SKEL_ROOT",
    "SKEL_Pelvis",
    "SKEL_L_Thigh",
    "SKEL_L_Calf",
    "SKEL_L_Foot",
    "SKEL_L_Toe0",
    "SKEL_L_Toe10",
    "SKEL_L_Toe20",
    "SKEL_R_Thigh",
    "SKEL_R_Calf",
    "SKEL_R_Foot",
    "SKEL_R_Toe0",
    "SKEL_R_Toe10",
    "SKEL_R_Toe20",
    "SKEL_Spine_Root",
    "SKEL_Spine0",
    "SKEL_Spine1",
    "SKEL_Spine2",
    "SKEL_Spine3",
    "SKEL_Spine4",
    "SKEL_Spine5",
    "SKEL_Spine6",
    "SKEL_L_Clavicle",
    "SKEL_L_UpperArm",
    "SKEL_L_Forearm",
    "SKEL_L_Hand",
    "SKEL_L_Finger00",
    "SKEL_L_Finger01",
    "SKEL_L_Finger02",
    "SKEL_L_Finger10",
    "SKEL_L_Finger11",
    "SKEL_L_Finger12",
    "SKEL_L_Finger13",
    "SKEL_L_Finger20",
    "SKEL_L_Finger21",
    "SKEL_L_Finger22",
    "SKEL_L_Finger23",
    "SKEL_L_Finger30",
    "SKEL_L_Finger31",
    "SKEL_L_Finger32",
    "SKEL_L_Finger33",
    "SKEL_L_Finger40",
    "SKEL_L_Finger41",
    "SKEL_L_Finger42",
    "SKEL_L_Finger43",
    "SKEL_L_Acromion",
    "SKEL_L_Scapula",
    "SKEL_Neck0",
    "SKEL_Neck1",
    "SKEL_Neck2",
    "SKEL_Head",
    "SKEL_R_Clavicle",
    "SKEL_R_UpperArm",
    "SKEL_R_Forearm",
    "SKEL_R_Hand",
    "SKEL_R_Finger00",
    "SKEL_R_Finger01",
    "SKEL_R_Finger02",
    "SKEL_R_Finger10",
    "SKEL_R_Finger11",
    "SKEL_R_Finger12",
    "SKEL_R_Finger13",
    "SKEL_R_Finger20",
    "SKEL_R_Finger21",
    "SKEL_R_Finger22",
    "SKEL_R_Finger23",
    "SKEL_R_Finger30",
    "SKEL_R_Finger31",
    "SKEL_R_Finger32",
    "SKEL_R_Finger33",
    "SKEL_R_Finger40",
    "SKEL_R_Finger41",
    "SKEL_R_Finger42",
    "SKEL_R_Finger43",
    "SKEL_R_Acromion",
    "SKEL_R_Scapula",
    "SKEL_L_Collarbone",
    "SKEL_R_Collarbone",
];
/// GTA's classic bone tags, checked through `GET_PED_BONE_COORDS` as a second source.
const TRACE_TAGS: &[(&str, i32)] = &[
    ("SKEL_Pelvis", 11816), ("SKEL_Head", 31086), ("SKEL_R_Hand", 57005), ("SKEL_L_Hand", 18905),
    ("SKEL_R_Forearm", 28252), ("SKEL_R_UpperArm", 40269), ("SKEL_R_Clavicle", 10706),
];

/// Bone tracer: logs where the game puts Jason's bones while the traced clip plays (`anim-trace:`
/// lines in viper.log), to compare the in-game pose with the offline retarget.
fn trace(g: &Game<'_>, me: viper::ScriptHandle, ms: u64, mapped: &mut bool) {
    if ms > TRACE_MS {
        return;
    }
    if !*mapped {
        *mapped = true;
        for name in TRACE_BONES {
            let i = commands::entity_bone_index_by_name(g, me, joaat(name));
            viper::log!("anim-trace: map {name} hash={:#010x} index={i}", joaat(name));
        }
        for (name, tag) in TRACE_TAGS {
            viper::log!("anim-trace: map-tag {name} tag={tag} index={}", commands::ped_bone_index(g, me, *tag));
        }
    }
    let c = commands::entity_coords(g, me);
    viper::log!("anim-trace: t={ms} entity {:.4} {:.4} {:.4}", c.x, c.y, c.z);
    for name in TRACE_BONES {
        let i = commands::entity_bone_index_by_name(g, me, joaat(name));
        if i < 0 {
            continue;
        }
        let p = commands::world_position_of_entity_bone(g, me, i);
        viper::log!("anim-trace: t={ms} {name} {:.4} {:.4} {:.4}", p.x, p.y, p.z);
    }
    for (name, tag) in TRACE_TAGS {
        let p = commands::ped_bone_coords(g, me, *tag);
        viper::log!("anim-trace: t={ms} tag:{name} {:.4} {:.4} {:.4}", p.x, p.y, p.z);
    }
}

/// Stops the clip that plays and ends looping.
pub fn stop(g: &Game<'_>, st: &Shared) {
    let (cur, using) = {
        let mut s = st.borrow_mut();
        s.generation = s.generation.wrapping_add(1);
        (s.current.take(), s.using)
    };
    match cur {
        Some(i) => {
            commands::stop_anim_task(g, commands::player_ped(g), joaat(using.0), joaat(using.1), 0.125);
            say(st, format!("Stopped {}", CLIPS[i].label));
        }
        None => say(st, String::from("Nothing is playing")),
    }
}
