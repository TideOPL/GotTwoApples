"""Write the disassembly dumps in docs/research/carinput/disasm/ from the exe (read-only on the exe).

Run from menyoo-dx12-src:

    python -I docs/research/carinput/tools/make_dumps.py [--exe PATH] [--pylib DIR]

Every dump is "==== name @ 0xRVA" followed by one instruction per line, as tools/cre.py prints it; whole functions
stop at their .pdata end (or after the instruction limit given here, marked "... (truncated)"). check_notes.py
re-decodes every line of every dump against the exe, so a dump that no longer matches fails the check.
"""
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from cre import DEFAULT_EXE, DEFAULT_PYLIB, Exe  # noqa: E402

OUT = os.path.join(os.path.dirname(HERE), "disasm")

# file -> [(name, rva, max instructions)]
DUMPS = {
    "1-store.txt": [
        ("veh_ci_store(veh_id,key64,&val,flags)", 0x1631990, 200),
        ("ci_store(comp,key64,&val,flags,extra)", 0x5299A50, 200),
        ("ci_store_inner", 0x5299CA0, 1400),
        ("ci_write_wins(def_flags,existing,new)", 0x529AA10, 300),
        ("ci_key_allowed(comp,key64)", 0x529A9F0, 100),
        ("ci_mark_dirty", 0x529A9D0, 100),
        ("ci_pending_lookup(comp,?,key64)", 0x5299C40, 200),
        ("ci_value_float(&out,f32)", 0x4EC2E30, 50),
        ("ci_set_brake(comp,f32)", 0x5299B70, 200),
        ("ci_set_handbrake(comp,bool)", 0x5299B00, 200),
        ("ci_set_enabled(comp,key64,bool)", 0x4FDADB0, 300),
    ],
    "2-read.txt": [
        ("veh_steer_comp(veh_id)", 0x4EC2D10, 100),
        ("ci_fetch(comp,&out8,key64)", 0x4EC2DA0, 200),
        ("ci_value_as_float(f32bits,type)", 0x4EC2D90, 50),
        ("ci_def_of(comp,key64)", 0x4EC2F60, 200),
        ("ci_default(comp,key64)", 0x4EC2E80, 200),
        ("ci_get_steering(comp)", 0x54943E0, 100),
        ("ci_get_steering_scaled(comp)", 0x4FE3410, 100),
        ("ci_get_throttle(comp)", 0x4EC2D60, 100),
        ("ci_get_brake(comp)", 0x4EC2F00, 100),
        ("ci_get_handbrake(comp)", 0x4FCF9D0, 100),
        ("ci_has_value(count,entries,key)", 0x5048660, 100),
        ("ci_value_entry(count,entries,key64)", 0x4EC2E20, 100),
        ("steer_scale(veh_id,class)", 0x5415810, 50),
        ("new_value_entry(vec,key,?)", 0x31BF30, 200),
    ],
    "3-resolve.txt": [
        ("ci_resolve_driver(comp)", 0x51D7140, 300),
        ("ci_resolve(comp)", 0x51D7610, 1400),
        ("ci_resolve_gate(owner,rate)", 0x51D74F0, 100),
        ("ci_system_update_a", 0x3D1DB80, 600),
        ("ci_system_update_b", 0x3D1DE20, 600),
    ],
    "4-natives.txt": [
        ("SET_VEHICLE_CONTROL_INPUT_FLOAT_handler", 0x38268E0, 100),
        ("SET_VEHICLE_CONTROL_INPUT_FLOAT_impl", 0x5D96B10, 200),
        ("SET_VEHICLE_CONTROL_INPUT_INT_handler", 0x3826940, 100),
        ("SET_VEHICLE_CONTROL_INPUT_INT_impl", 0x5D96A80, 200),
        ("TRY_GET_VEHICLE_CONTROL_INPUT_VALUE_handler", 0x3826A10, 100),
        ("TRY_GET_VEHICLE_CONTROL_INPUT_VALUE_impl", 0x3826D90, 200),
        ("try_get_inner(&out,veh_id,key64)", 0x3826E10, 200),
        ("TRY_GET_VEHICLE_CONTROL_INPUT_INT_handler", 0x38269A0, 100),
        ("TRY_GET_VEHICLE_CONTROL_INPUT_INT_impl", 0x3826E60, 200),
        ("SET_VEHICLE_CONTROL_INPUT_ENABLED_handler", 0x3826AE0, 100),
        ("SET_VEHICLE_CONTROL_INPUT_ENABLED_impl", 0x3826C90, 200),
        ("SET_VEHICLE_BRAKE_handler", 0x4A92090, 100),
        ("SET_VEHICLE_BRAKE_impl", 0x4A9EDB0, 200),
        ("SET_VEHICLE_HANDBRAKE_handler", 0x4A93540, 100),
        ("SET_VEHICLE_HANDBRAKE_impl", 0x5E8B6B0, 200),
        ("IS_VEHICLE_HANDBRAKE_ON_handler", 0x4A8A160, 100),
        ("IS_VEHICLE_HANDBRAKE_ON_impl", 0x4AA7740, 200),
        ("SET_VEHICLE_STEER_BIAS_handler", 0x4A94900, 100),
        ("SET_VEHICLE_STEER_BIAS_impl", 0x4A9C210, 200),
        ("SET_VEHICLE_SMOOTH_STEERING_handler", 0x4A94720, 100),
        ("SET_VEHICLE_SMOOTH_STEERING_impl", 0x4A9C3F0, 200),
        ("TASK_VEHICLE_TEMP_ACTION_handler", 0x44CA420, 100),
        ("SET_VEHICLE_ENGINE_ON_impl", 0x1B8A8E0, 300),
        ("SET_VEHICLE_KEEP_ENGINE_ON_WHEN_ABANDONED_impl", 0x4A9CF60, 200),
        ("SET_VEHICLE_FORWARD_SPEED_impl", 0x213B820, 300),
        ("set_entity_velocity(ph_inst,ent_id,&vec4,1)", 0x28B690, 400),
    ],
    "5-candidates.txt": [
        ("write_driving_inputs(comp,&inputs,flags)", 0x185DAC0, 300),
        ("parked_inputs(comp)", 0x185DA30, 200),
        ("input_prep(comp)", 0x185DC80, 600),
        ("parked_inputs_caller", 0x4883730, 300),
        ("ai_task_input_hook(this,comp)", 0x1284C80, 300),
        ("ai_task_def_flags_get", 0x1284F10, 100),
        ("ai_task_def_flags_set", 0x1284F30, 100),
        ("ai_task_input_unhook(this)", 0x21336B0, 300),
        ("ci_component_init", 0x3D1EE50, 1200),
        ("veh_key_applicable(comp,key64)", 0x565560, 1200),
        ("ai_read_pending_inputs", 0x49FD260, 1200),
        ("forced_steer(comp,angle)", 0x121DC50, 100),
        ("forced_steer_caller", 0x121DA70, 300),
        ("ai_task_writer_flags", 0x49A5560, 100),
    ],
}


def main():
    exe_path, pylib = DEFAULT_EXE, DEFAULT_PYLIB
    args = sys.argv[1:]
    for opt in ("--exe", "--pylib"):
        if opt in args:
            i = args.index(opt)
            val = args[i + 1]
            del args[i:i + 2]
            if opt == "--exe":
                exe_path = val
            else:
                pylib = val
    X = Exe(exe_path, pylib)
    os.makedirs(OUT, exist_ok=True)
    for fname, items in DUMPS.items():
        lines = []
        for name, rva, maxn in items:
            lines += X.dis_func(name, rva, maxn)
            lines.append("")
        with open(os.path.join(OUT, fname), "w", encoding="utf-8", newline="\n") as f:
            f.write("\n".join(lines))
        print(f"{fname}: {len(items)} functions, {len(lines)} lines")


if __name__ == "__main__":
    main()
