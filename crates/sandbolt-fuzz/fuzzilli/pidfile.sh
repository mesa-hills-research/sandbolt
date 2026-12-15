# run.sh and stop.sh source this file. The campaign's fuzzilli.pid records
# Fuzzilli's process ID, start time, and boot ID. Together they identify the
# original process even if the system reuses the ID.

# Prints a process's start time in clock ticks since boot.
start_time() {
    local stat fields
    stat=$(cat "/proc/$1/stat" 2>/dev/null) || return 1
    # Skip the parenthesized command name because it can contain spaces.
    read -r -a fields <<<"${stat##*) }"
    echo "${fields[19]}"
}

# Records process $2 as the Fuzzilli of campaign $1.
write_pidfile() {
    echo "$2 $(start_time "$2") $(cat /proc/sys/kernel/random/boot_id)" >"$1/fuzzilli.pid"
}

# Prints the process number of campaign $1's Fuzzilli while it runs, and
# fails otherwise.
running_fuzzilli() {
    local pid started boot
    read -r pid started boot 2>/dev/null <"$1/fuzzilli.pid" || return 1
    [ -n "${boot:-}" ] || return 1
    [ "$(cat /proc/sys/kernel/random/boot_id)" = "$boot" ] || return 1
    [ "$(start_time "$pid" || true)" = "$started" ] || return 1
    echo "$pid"
}
