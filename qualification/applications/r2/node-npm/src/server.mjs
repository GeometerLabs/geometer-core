import { createServer } from "node:http";
createServer((req, res) => res.end("ok")).listen(process.env.PORT ?? 3000);
