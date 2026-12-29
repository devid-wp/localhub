# Compare first and last counters only when the same TLS socket stayed open.
$1=="CLK_TCK" { hz=$2 }
$1 ~ /^[0-9]+[.][0-9]+$/ && NF==10 {
    if (!n) {
        start=$1; ht=$3; hw=$4; at=$6; aw=$7
        socket=$8; sent=$9; received=$10
    }
    if (socket!=$8 || $9<sent || $10<received) invalid=1
    n++
    secs=$1-start; cpu_h=$3-ht; cpu_a=$6-at; writes_h=$4-hw; writes_a=$7-aw
    tx=$9-sent; rx=$10-received; h+=$2; a+=$5
    if ($2+$5>peak) peak=$2+$5
}
END {
    if (n<61 || secs<600 || invalid || !hz) { print "Incomplete run or changed connection"; exit 1 }
    printf "%d samples over %.2f seconds\n",n,secs
    printf "RSS KiB mean hub %.1f agent %.1f combined %.1f, peak combined %d\n",h/n,a/n,(h+a)/n,peak
    printf "CPU %% of one core hub %.4f agent %.4f\n",100*cpu_h/hz/secs,100*cpu_a/hz/secs
    printf "Storage writes (bytes) hub %d agent %d\n",writes_h,writes_a
    printf "TLS TCP payload bytes sent %d received %d, %.1f B/s combined\n",tx,rx,(tx+rx)/secs
}
