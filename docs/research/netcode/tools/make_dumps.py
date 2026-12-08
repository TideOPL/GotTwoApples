"""Regenerate disasm/*.txt (whole functions, bounds from .pdata; leaf functions without .pdata stop at int3).
Usage: python -I make_dumps.py <pylib> <exe> <out dir>
"""
import os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from netre import Exe

DUMPS = {
    "natives-stubs.txt": [
        ("NETWORK_GET_ENTITY_IS_NETWORKED", 0x04C14A70),
        ("_NETWORK_GET_ENTITY_OWNER", 0x04C14AC0),
        ("_GET_PHYSICAL_ENTITY_OWNER_PLAYER", 0x03C0BFE0),
        ("NETWORK_HAS_CONTROL_OF_NETWORK_ID", 0x04C14EE0),
        ("NETWORK_REQUEST_CONTROL_OF_NETWORK_ID", 0x04C152B0),
        ("SET_NETWORK_ID_EXISTS_ON_ALL_MACHINES", 0x04C16F00),
        ("NETWORK_UNREGISTER_NETWORKED_ENTITY", 0x04C15EC0),
        ("_SET_LOCAL_PED_NETWORK_VISIBLE", 0x04C16E00),
        ("_IS_REPLICATED_OBJECT_REGISTERED", 0x04C143E0),
        ("_IS_REPLICATED_OBJECT_LOCAL", 0x04C14390),
        ("_HAS_CONTROL_OF_REPLICATED_OBJECT", 0x04C13E90),
        ("_GET_LOCAL_ID_OF_REPLICATED_OBJECT", 0x04C13550),
        ("_NETWORK_SET_REPLICATED_OBJECT_FLAGS", 0x04C15430),
        ("_UNREGISTER_REPLICATED_OBJECT", 0x04C180E0),
        ("NETWORK_IS_SIGNED_ONLINE", 0x04C15260),
        ("_CAN_ACCESS_MULTIPLAYER", 0x04C12540),
        ("NETWORK_IS_HOST_OF_THIS_SCRIPT", 0x04C15040),
        ("NETWORK_GET_THIS_SCRIPT_IS_NETWORK_SCRIPT", 0x04C14CB0),
        ("NETWORK_IS_IN_TUTORIAL_SESSION", 0x04C15090),
        ("NETWORK_GET_PLAYER_FROM_GAMER_HANDLE", 0x04C14BB0),
        ("PLAYER::GET_PLAYER_INDEX", 0x04501320),
    ],
    "natives-players.txt": [
        ("NETWORK_GET_PLAYER_INDEX_FROM_PED", 0x04C14C00),
        ("netplayer_index_from_ped", 0x04C1DF30),
        ("ped_has_player_control_comp", 0x04E52850),
        ("ped_has_player_control_comp_body", 0x04E52860),
        ("NETWORK_IS_PLAYER_ACTIVE", 0x04C15140),
        ("is_player_active", 0x006382F0),
        ("NETWORK_IS_PLAYER_A_PARTICIPANT", 0x04C150E0),
        ("is_player_a_participant", 0x04C1DD80),
        ("player_is_zero", 0x00688E20),
        ("NETWORK_IS_PLAYER_INDEX_VALID", 0x04C151A0),
        ("is_player_index_valid", 0x04C1DD70),
        ("PLAYER::GET_PLAYER_PED", 0x045013E0),
        ("get_player_ped", 0x004B02E0),
        ("player_index_to_ped", 0x004B0330),
        ("get_ped_net_player (trainer key)", 0x00E4F330),
        ("ped_comp_4a", 0x04F68B80),
        ("get_net_player (trainer key)", 0x01397390),
    ],
    "natives-other-real.txt": [
        ("_REGISTER_REPLICATED_OBJECT_ASYNC", 0x04C161B0),
        ("register_replicated_object_async", 0x04C1CD20),
        ("GET_NETWORK_TIME", 0x04C13730),
        ("get_network_time", 0x021469C0),
        ("NETWORK_SET_VEHICLE_DRIVEN_LOCATION", 0x04C154C0),
        ("set_vehicle_driven_location", 0x02146990),
        ("script_thread_object", 0x00A54D90),
        ("_DECOR_REGISTER_NETWORKED", 0x03CDA630),
        ("decor_register_networked", 0x03CDA930),
        ("NETWORK_HANDLE_FROM_PLAYER", 0x04C14DB0),
        ("gamer_handle_from_player", 0x04C1DEB0),
        ("NETWORK_RESURRECT_LOCAL_PLAYER", 0x04C15360),
        ("resurrect_local_player", 0x04C1DAD0),
    ],
    "transport.txt": [
        ("udp_socket_open", 0x041E6680),
        ("socket_create", 0x041E64E0),
        ("socket_user_1", 0x041E60D0),
        ("socket_user_2", 0x041E86A0),
        ("net_state_set", 0x01DEC210),
        ("net_state_poll", 0x00266EA0),
        ("net_sockets_allowed", 0x041E1E10),
        ("net_initialised", 0x041E1E00),
        ("net_is_up", 0x000F9D50),
        ("net_forced_off", 0x04F942E0),
        ("net_is_up_thunk", 0x000F9D70),
        ("net_is_up_body", 0x000F9D80),
        ("xnetworking_get_connectivity_hint", 0x055E0E30),
        ("socket_sendto", 0x041E7530),
        ("socket_recvfrom", 0x041E8050),
    ],
    "motion.txt": [
        ("TASK_GO_STRAIGHT_TO_COORD", 0x044C5BE0),
        ("SET_PED_DESIRED_MOVE_BLEND_RATIO", 0x044C3900),
        ("GET_PED_DESIRED_MOVE_BLEND_RATIO", 0x044BF300),
        ("GET_PED_CURRENT_MOVE_BLEND_RATIO", 0x04BCC240),
        ("_PED_GET_MOVE_BLEND_RATIO_FOR_SPEED", 0x04BD3050),
        ("SET_PED_DESIRED_HEADING", 0x04BD89B0),
        ("FORCE_PED_MOTION_STATE", 0x04BCA100),
        ("_TASK_FORCE_SHOOT_AT_COORD_WHILE_AIMING", 0x044C59B0),
        ("TASK_GO_TO_COORD_WHILE_AIMING_AT_COORD", 0x044C5F80),
        ("TASK_JUMP", 0x044C6EF0),
        ("TASK_CLIMB", 0x044C4720),
        ("TASK_FOLLOW_TO_OFFSET_OF_ENTITY", 0x044C58A0),
    ],
}


def main():
    pylib, exe, out = sys.argv[1:4]
    X = Exe(pylib, exe)
    for fname, fns in DUMPS.items():
        lines = []
        for name, r in fns:
            lines += X.dis_func(name, r, maxn=400)
            lines.append("")
        with open(os.path.join(out, fname), "w", newline="\n") as f:
            f.write("\n".join(lines))
        print(fname, len(fns), "functions,", sum(1 for l in lines if l.startswith("0x")), "instructions")


if __name__ == "__main__":
    main()
