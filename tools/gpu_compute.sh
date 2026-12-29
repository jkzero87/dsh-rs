# gpu_compute.sh: sourced by manifiestate_rust, engine_watch.sh and gpu_check.sh.
#
# compute_procs N: one line "PID NAME" for each compute process on GPU N; nothing when there is
# none or nvidia-smi cannot answer. N may be a list (0,1): the lines of all those cards. Only type C counts. Desktop processes are type G or C+G, and
# --query-compute-apps lists the C+G ones too (warp-terminal, claude-desktop), so the type is read
# from -q -d PIDS.
compute_procs() {
  nvidia-smi -i "$1" -q -d PIDS 2>/dev/null | awk '
    { v = $0; sub(/^[^:]*: */, "", v) }
    /^ *Process ID +:/ { pid = v }
    /^ *Type +:/       { type = v }
    /^ *Name +:/       { split(v, w, " "); if (type == "C") print pid, w[1] }'
}
# compute_holders N: the same on one line, for messages: "PID NAME, PID NAME"
compute_holders() { compute_procs "$1" | paste -sd, | sed 's/,/, /g'; }
