require('pinpoint-node-agent');
const http = require('http');

http.createServer((req: import('http').IncomingMessage, res: import('http').ServerResponse) => {
  const quantity = Number(new URL(req.url!, 'http://localhost').searchParams.get('qty'));
  const fee: number = quantity >= 3 ? 0 : 3000;
  setTimeout(() => res.end(String(fee)), 8 + Math.random() * 40);
}).listen(18105, '127.0.0.1');
