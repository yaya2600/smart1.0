-- Legacy AES-CTR transport removal: ECDH Native Wire v3 is the only transport.
-- Drop all stored AES session key material and CTR bookkeeping columns.
ALTER TABLE ts_agents DROP COLUMN aes_key;
ALTER TABLE ts_agents DROP COLUMN aes_iv;
ALTER TABLE ts_agents DROP COLUMN aes_key_enc;
ALTER TABLE ts_agents DROP COLUMN aes_iv_enc;
ALTER TABLE ts_agents DROP COLUMN ctr_block_offset;
ALTER TABLE ts_agents DROP COLUMN legacy_ctr;
