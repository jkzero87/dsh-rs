#!/bin/sh
# Probe target for the dsh-rs piece 4b differential harness.
# Prints: cwd, argv, sorted env, /proc/self/fd listing, and fdinfo flags for
# fds 0,1,2,3,7. External tools referenced by absolute path so a replaced or
# minimal environment (request.env only) cannot break the probe.
echo "PROBE_START"
echo "CWD=$(pwd)"
echo "ARGV_BEGIN"
i=0
for a in "$@"; do
	echo "ARG$i=$a"
	i=$((i + 1))
done
echo "ARGV_END"
echo "ENV_BEGIN"
/usr/bin/env | /usr/bin/sort
echo "ENV_END"
echo "FDLIST_BEGIN"
/bin/ls -l /proc/self/fd 2>&1
echo "FDLIST_END"
for fd in 0 1 2 3 7; do
	f="/proc/self/fdinfo/$fd"
	if [ -r "$f" ]; then
		# Read without command substitution: dash replaces fd 1 with an
		# internal capture pipe inside $(...), which would report the wrong
		# file status flags.
		flags=""
		while read -r key value; do
			if [ "$key" = "flags:" ]; then
				flags="$value"
			fi
		done < "$f"
		echo "FDINFO $fd $flags"
	else
		echo "FDINFO $fd absent"
	fi
done
echo "PROBE_END"