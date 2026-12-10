echo "hello!"
env | perl -pe 's~/~:~g'
env | perl -pe 's~/~:~g' >env.txt
cat /etc/xin/inputs.json | jq > inputs.json
echo $PATH >path.json
