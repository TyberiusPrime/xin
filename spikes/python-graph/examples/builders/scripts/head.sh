# The first data row: head.sh <table> <out>
sed -n 2p "$1" > "$2"
