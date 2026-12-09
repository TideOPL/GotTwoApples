"""Guess the names of vehicle control-input keys (joaat hashes) from a word list of driving words.

usage: python -I docs/research/carinput/tools/keynames.py [0xHASH ...]
With no hashes it tries the keys this research found next to steering/throttle/brake/handbrake.
Only names whose joaat matches exactly are printed; unmatched hashes stay unnamed in NOTES.md.
"""
import itertools
import sys

sys.path.insert(0, __import__("os").path.dirname(__file__))
from cre import joaat  # noqa: E402

KEYS = [0x74D5E091, 0xEA0151DC, 0x0E83633C, 0x281E61A5, 0xCF46BC1A, 0x3E97D654, 0xFDFFBE30, 0x3F4BB8CC,
        0xCB2448C6, 0x0BE03207, 0x72510704, 0x0ED3880E, 0x6C30709D, 0xAEC06827, 0x6AA906A9, 0x8D02449C,
        0x7B94A32B, 0x2071354C, 0xA20456F1, 0xC6CCCBBC, 0x67B210B4, 0xC90654B7, 0xC3A0AAAF, 0xB35A9017,
        0xE9CA6A88, 0x4008455B, 0x3E34681F]

WORDS = """steering steer steer_angle steering_angle steering_input steer_input steering_bias steer_bias
throttle brake handbrake hand_brake reverse gear clutch accelerate accelerator acceleration decelerate
pitch yaw roll lean lean_forward lean_back lean_left lean_right up down left right forward backward
horn siren boost nitrous nos jump hydraulics hop drift burnout rear_steering rear_steer steering_rear
yaw_input pitch_input roll_input throttle_input brake_input handbrake_input
lift descend ascend hover rudder elevator aileron flaps landing_gear thrust vtol
pedal pedals gas speed cruise cruise_control target_speed max_speed limiter speed_limit
engine ignition start_engine stop_engine kill_engine stall
lights headlights indicator indicator_left indicator_right hazard hazards
look_behind look horn_input sprint pedal_power pedalling pedaling
paddle sail anchor
smooth smoothed raw desired target current requested input value
control controls drive driving driver ai player script scripted override bias
steering_smoothing throttle_smoothing brake_smoothing
""".split()

PARTS = """steer steering throttle brake handbrake hand gear reverse clutch pitch yaw roll lean boost
input bias target desired smooth raw max min rate speed angle left right up down front rear
ai player script override value control axis analog digital pedal stick""".split()


def main():
    keys = [int(a, 16) for a in sys.argv[1:]] or KEYS
    want = set(keys)
    found = {}
    cands = set(WORDS)
    for a, b in itertools.product(PARTS, PARTS):
        if a != b:
            cands.add(f"{a}_{b}")
            cands.add(f"{a}{b}")
    for a, b, c in itertools.product(PARTS, PARTS, PARTS):
        cands.add(f"{a}_{b}_{c}")
    for w in cands:
        h = joaat(w)
        if h in want:
            found.setdefault(h, []).append(w)
    for k in keys:
        print(f"{k:#010x}: {', '.join(sorted(found.get(k, []))) or '-'}")


if __name__ == "__main__":
    main()
