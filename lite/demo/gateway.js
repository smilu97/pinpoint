require('pinpoint-node-agent');
const http = require('http');

http.createServer((req, res) => {
  const path = new URL(req.url, 'http://localhost').pathname;
  if (!['/checkout', '/quote'].includes(path)) return res.writeHead(404).end();
  const order = http.request({
    host: '127.0.0.1', port: 18102, path: req.url, method: 'POST', timeout: 5000,
  }, response => {
    res.writeHead(response.statusCode, {'Content-Type': 'application/json'});
    response.pipe(res);
  });
  order.on('timeout', () => order.destroy());
  order.on('error', () => res.writeHead(502).end());
  order.end();
}).listen(18101, '127.0.0.1');
