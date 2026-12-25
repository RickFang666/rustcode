export interface Edit {
  line: number;
  text: string;
}

export interface Command {
  id: string;
  file: string;
  edit: Edit;
}

export interface Workspace {
  read(path: string): Promise<string>;
  applyEdit(source: string, edit: Edit): Promise<void>;
}
