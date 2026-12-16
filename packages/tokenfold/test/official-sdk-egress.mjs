import assert from 'node:assert/strict';
import { after } from 'node:test';
import net from 'node:net';
import { syncBuiltinESMExports } from 'node:module';
import dns from 'node:dns';
import http from 'node:http';
import https from 'node:https';
import http2 from 'node:http2';
import tls from 'node:tls';
import dgram from 'node:dgram';

let attempts = 0;
const blocked = () => {
  attempts++;
  throw Error('unexpected network entry point in injected SDK fixture');
};
globalThis.fetch = blocked;
net.Socket.prototype.connect = blocked;
net.connect = net.createConnection = tls.connect = http2.connect = dgram.createSocket = blocked;
http.request = http.get = https.request = https.get = blocked;
dns.lookup = dns.resolve = dns.promises.lookup = dns.promises.resolve = blocked;
syncBuiltinESMExports();
after(() => assert.equal(attempts, 0));
