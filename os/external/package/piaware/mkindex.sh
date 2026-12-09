#!/bin/sh
# Writes pkgIndex.tcl for the Tcl files in a directory from their
# "package provide" lines (pkg_mkIndex would need the target's Tcl).
# Files providing the same package are all sourced.
cd "$1" || exit 1
grep -H '^package provide ' *.tcl *.codec 2>/dev/null |
awk -F: '{ split($2, w, " "); k = w[3] " " w[4]; f[k] = f[k] "source [file join $dir " $1 "]; " }
     END { for (k in f) print "package ifneeded " k " \"" f[k] "\"" }' > pkgIndex.tcl
