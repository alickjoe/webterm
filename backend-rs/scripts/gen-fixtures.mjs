// Generates compatibility fixtures with the *Node.js* stack used by the legacy
// TypeScript backend (level/classic-level, bcrypt, jsonwebtoken, node:crypto).
// The Rust test suite (tests/compat.rs) asserts it can read all of them.
//
// Usage (from repo root):
//   docker run --rm -v "$PWD/backend-rs:/work" -w /work/scripts node:20 \
//     sh -c "npm i --no-save --no-package-lock --silent level@8 bcrypt@5 jsonwebtoken@9 && node gen-fixtures.mjs; rm -rf node_modules"
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { Level } from 'level';
import bcrypt from 'bcrypt';
import jwt from 'jsonwebtoken';

const out = path.resolve('../tests/fixtures');
const dbDir = path.join(out, 'node-leveldb');
fs.rmSync(dbDir, { recursive: true, force: true });
fs.mkdirSync(out, { recursive: true });

const MASTER_SECRET = 'fixture-master-secret';
const JWT_SECRET = 'fixture-jwt-secret';
const USER_ID = '0b9c2f3e-8a7d-4e21-9c3b-6f1d2e3a4b5c';

function encrypt(plaintext, userId) {
  const key = Buffer.from(crypto.hkdfSync('sha256', MASTER_SECRET, userId, 'webterm-encryption', 32));
  const iv = crypto.randomBytes(12);
  const cipher = crypto.createCipheriv('aes-256-gcm', key, iv, { authTagLength: 16 });
  let enc = cipher.update(plaintext, 'utf8', 'base64');
  enc += cipher.final('base64');
  return `${iv.toString('base64')}:${cipher.getAuthTag().toString('base64')}:${enc}`;
}

const password = 'P@ssw0rd-中文';
const secretText = 'ssh-secret-密码-🔑';
const ciphertext = encrypt(secretText, USER_ID);
const passwordHash = await bcrypt.hash(password, 12);
const token = jwt.sign({ sub: USER_ID, username: 'alice' }, JWT_SECRET, { expiresIn: '100y' });

const user = {
  id: USER_ID,
  username: 'alice',
  email: 'alice@example.com',
  passwordHash,
  createdAt: '2024-01-01T00:00:00.000Z',
  updatedAt: '2024-01-01T00:00:00.000Z',
};

const connKey = (i) => `conn:${USER_ID}:00000000-0000-4000-8000-${String(i).padStart(12, '0')}`;
const filler = 'x'.repeat(256);

// Phase 1: bulk data. Re-opening the DB recovers the write-ahead log into a
// snappy-compressed .ldb table, so the fixture exercises the table format.
let db = new Level(dbDir, { valueEncoding: 'utf8' });
await db.open();
await db.put(`user:${USER_ID}`, JSON.stringify(user));
await db.put('user:username:alice', USER_ID);
await db.put('user:email:alice@example.com', USER_ID);
for (let i = 0; i < 1000; i++) {
  await db.put(connKey(i), JSON.stringify({ name: `host-${i}`, pad: filler }));
}
for (let i = 0; i < 1000; i += 2) {
  await db.del(connKey(i));
}
await db.close();

// Phase 2: newer writes/deletes that stay in the .log and shadow table entries.
db = new Level(dbDir, { valueEncoding: 'utf8' });
await db.open();
await db.put(`history:${USER_ID}`, JSON.stringify(['ls -la', 'echo 你好']));
for (let i = 1; i < 1000; i += 4) {
  await db.del(connKey(i));
}
await db.put(connKey(3), JSON.stringify({ name: 'host-3-updated', pad: filler }));
await db.put('unicode:键', '值✓');
await db.put('after:prefix', 'z');
await db.close();

fs.writeFileSync(
  path.join(out, 'node-fixtures.json'),
  JSON.stringify(
    { masterSecret: MASTER_SECRET, jwtSecret: JWT_SECRET, userId: USER_ID, password, secretText, ciphertext, passwordHash, token },
    null,
    2,
  ) + '\n',
);
console.log('fixtures written to', out);
