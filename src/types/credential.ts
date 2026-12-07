export type Credential = {
  id: string;
  credentialId: string;
  name: string;
  assigned: string;
  lastUsed: string;
  status: "Active" | "Revoked";
  expiresAt: string | null;
};

export type CredentialDraft = {
  name: string;
  credentialId: string;
  assigned: string;
  active: boolean;
  expiresAt: string;
};
